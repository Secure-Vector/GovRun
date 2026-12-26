//! GovRun's native harness: the agent loop wired to the workspace, with
//! its own pane. It runs two ways:
//!
//! - inside the launcher, as `govrun harness --child` in a tile's PTY,
//!   exactly like any other engine: the launcher records the task's start
//!   and finish, the harness writes every other audit row itself;
//! - standalone, as `govrun harness`, full screen with the wordmark and
//!   mascot banner, recording the whole task itself.

pub mod access;
pub mod app_audit;
pub mod appcard;
pub mod attach;
pub mod cd;
pub mod choices;
pub mod cmdlist;
pub mod copy;
pub mod decidecard;
pub mod decidelist;
pub mod delegcard;
pub mod extensions;
pub mod full;
mod gc;
pub mod goal;
pub mod help_screen;
pub mod history;
pub mod jobs;
pub mod keycard;
pub mod learning;
pub mod lifecycle;
pub mod list;
pub(crate) mod markdown;
pub mod mention;
pub mod model_cost;
pub mod month;
pub mod notify;
pub mod observer;
pub mod pane;
pub mod perms;
pub mod place;
pub mod prices_cli;
pub mod prices_pane;
pub mod queue;
pub mod receipt;
pub mod remember;
pub mod remote;
pub mod rewind;
pub mod schedule;
pub mod screens;
pub mod session;
pub mod setup;
pub mod slash;
pub mod strip;
pub mod term;
pub mod timeline;
pub mod undo;
pub mod voice;
/// The one waiting indicator, from govrun-tui (shared with the launcher).
pub use govrun_tui::waiting;
pub mod wiring;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use govrun_agent::{Agent, AskHandle};
use govrun_audit::LocalAudit;
use govrun_core::{Event, EventKind, FinishReason};
use govrun_govern::{AuditSink, Mode};
use tokio::sync::mpsc as tmpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use observer::{ChannelObserver, PaneEvent, Totals};
pub use pane::{PaneAction, PaneInfo, PaneState};
use std::io::Write as _;
pub use wiring::{ProviderFactory, anthropic_factory};

/// How long a draw waits for input before looking at the loop again.
const TICK: Duration = Duration::from_millis(50);

/// The harness's command line.
#[derive(Debug, Clone, Default)]
pub struct HarnessArgs {
    /// The task id: given by the launcher (`--task`), else a new one.
    pub task: Option<Uuid>,
    pub name: Option<String>,
    /// Empty takes [`govrun_core::NATIVE_DEFAULT_MODEL`].
    pub model: Option<String>,
    /// `--effort`: wins over `[model] effort` for the run; `None` keeps
    /// the policy's level (or the provider's own default).
    pub effort: Option<govrun_provider::Effort>,
    pub enforce: bool,
    /// `--auto`: auto-approve for this run (beats `[gate] auto_approve`).
    pub auto: bool,
    /// `--manual`: auto-approve off for this run (beats `--auto`).
    pub manual: bool,
    /// The user's `[gate] auto_approve` (see [`wiring::resolve_auto`]).
    pub user_auto: Option<bool>,
    /// Auto-approve when nothing sets it: on from the command line; the
    /// default `false` keeps a caller that did not read the config off.
    pub auto_fallback: bool,
    /// A session to resume: its id or a unique prefix.
    pub resume: Option<String>,
    pub cwd: PathBuf,
    pub prompt: Option<String>,
    /// `--resume-on-reset=true|false`: wait out a usage limit, or fail the
    /// turn; `None` keeps `[limits] resume_on_reset` (on by default).
    pub resume_on_reset: Option<bool>,
}

/// How the session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// `/quit`, Ctrl-D, or the end of input.
    Completed,
    /// A double Ctrl-C.
    Interrupted,
    /// A fatal error (the provider could not be built, the loop failed).
    Failed,
}

impl Finish {
    pub fn reason(self) -> FinishReason {
        match self {
            Finish::Completed => FinishReason::Completed,
            // Ctrl-C twice: the user stopped it.
            Finish::Interrupted => FinishReason::StoppedByYou,
            Finish::Failed => FinishReason::Failed,
        }
    }

    /// The process exit code; the launcher reads the reason back from it
    /// (see [`FinishReason::from_exit_code`]).
    pub fn exit_code(self) -> i32 {
        match self {
            Finish::Completed => 0,
            Finish::Interrupted => 130,
            Finish::Failed => 1,
        }
    }
}

/// Everything a run needs besides its arguments.
pub struct Setup {
    pub args: HarnessArgs,
    /// Where the task's rows are read back from.
    pub audit: LocalAudit,
    /// Where rows are written; `None` writes to `audit`.
    pub sink: Option<Arc<dyn AuditSink>>,
    pub providers: ProviderFactory,
    pub connection: govrun_app::Connection,
    /// The live link to the app (retries discovery while no app answers);
    /// `None` keeps `connection` as it is.
    pub link: Option<govrun_app::AppLink>,
    /// Standalone: full screen with the banner, and the harness records
    /// the task's start and finish itself.
    pub standalone: bool,
    pub color: bool,
    pub mascot: bool,
    /// The welcome bot plays its Idle animation (`GOVRUN_MASCOT=still`
    /// keeps frame 0).
    pub animate: bool,
    /// The optional launcher is on (the welcome's launcher line).
    pub launcher: bool,
    pub version: String,
    /// The summarizer's time limit (default [`wiring::SUMMARY_TIMEOUT`]).
    pub summary_timeout: Duration,
    /// One muted line under the welcome card, shown until the first turn
    /// starts (why the full view is not showing, say). `None` shows none.
    pub opening_note: Option<String>,
    /// Plain `govrun`: how this harness grows into the launcher in its own
    /// terminal (`n n` or `/launcher`). `None`: `/launcher` opens the
    /// launcher in a new terminal window, as below [`GROW_COLS`] x
    /// [`GROW_ROWS`].
    pub grow: Option<Grow>,
    /// The user's `[budget]` limits; `None` reads them from the user
    /// config (a test passes its own).
    pub budget: Option<govrun_core::budget::Limits>,
    /// How a usage limit is waited out; `None` reads `[limits]` from the
    /// user config (a test passes its own).
    pub limit_wait: Option<govrun_core::limits::LimitWait>,
    /// `[limits] idle_minutes`: how long an unattended task or a sub-agent
    /// may show no activity. `None` reads the user config; `Some(None)` is
    /// never; a test passes a few milliseconds.
    pub idle_limit: Option<Option<Duration>>,
    /// `[remote]`: answering asks from another device. `None` is off;
    /// the binary passes the user config's (see
    /// [`govrun_core::config::user_remote`]).
    pub remote: Option<govrun_core::remote::RemoteSettings>,
    /// A test's channel in place of the ntfy one.
    pub remote_channel: Option<Arc<dyn remote::AnswerChannel>>,
    /// Builds the decision model's client; `None` is the real factory
    /// ([`wiring::decision_factory`]); a test passes a fake.
    pub decisions: Option<wiring::DecisionFactory>,
    /// The user config file the decision slot reads and saves; `None` is
    /// the user's own ([`setup::user_config_path`]); a test passes a temp file.
    pub user_config: Option<PathBuf>,
    /// `[images]`; `None` reads the user config (a test passes its own).
    pub images: Option<govrun_agent::images::ImageConfig>,
    /// Where the bell and the desktop notification go; `None` notifies
    /// nothing (the interactive binary passes
    /// [`notify::TerminalNotifier`]; a test passes a recording one).
    pub notifier: Option<Box<dyn notify::Notifier>>,
}

/// The smallest terminal the harness grows into the launcher in (the
/// launcher's floor: its rail and governance column beside a harness tile
/// that still draws the whole harness). Smaller, `/launcher` opens the
/// launcher in a new terminal window.
pub const GROW_COLS: u16 = 120;
/// See [`GROW_COLS`].
pub const GROW_ROWS: u16 = 30;

/// True when a `cols` x `rows` terminal is big enough to grow into the
/// launcher in place.
pub fn grow_fits(cols: u16, rows: u16) -> bool {
    cols >= GROW_COLS && rows >= GROW_ROWS
}

/// The launcher a harness grew into, running on the harness's terminal.
pub trait Grown: Send {
    /// Its process id: the one process that may vouch for the session's
    /// first screen.
    fn pid(&self) -> u32;
    /// Writes the one-time token to its standard input and closes it
    /// (never the environment, argv or disk).
    fn hand(&mut self, token: &str) -> std::io::Result<()>;
    /// True once it has ended.
    fn ended(&mut self) -> bool;
    /// Waits for it to end.
    fn wait(&mut self);
    /// Why it ended, when it failed: its exit status and the first line
    /// it wrote to its error output.
    fn reason(&mut self) -> Option<String> {
        None
    }
    /// `/launcher off`: asks it, over the channel only it and this
    /// harness hold, to let go of the terminal. True when it will (it
    /// closes and this harness takes the terminal back); false when other
    /// sessions are open in it.
    fn release(&mut self) -> std::io::Result<bool> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this launcher cannot let go of the terminal",
        ))
    }
}

/// Starts the launcher for session `task` on this terminal, its standard
/// input a pipe for the token (the harness has let go of the terminal
/// first). The session stays in this process: the launcher's tile is one
/// more screen of it.
pub type Grow = Box<dyn FnMut(Uuid) -> std::io::Result<Box<dyn Grown>> + Send>;

/// The launcher this harness grew into closed while the session runs.
pub const GREW_BACK: &str = "the launcher closed · this terminal shows the session again";

/// [`GREW_BACK`], with why when the launcher said.
pub fn grew_back_line(reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => format!("the launcher closed · {}", govrun_tui::sanitize(r)),
        None => GREW_BACK.to_string(),
    }
}

/// A one-time token: 32 bytes from the system's random source, as hex.
/// `None` where none can be read (no grow then).
pub fn grow_token() -> Option<String> {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut b = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut b))
            .ok()?;
        Some(b.iter().map(|x| format!("{x:02x}")).collect())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// `/launcher off` while the launcher hosts other sessions.
pub const OTHERS_OPEN: &str = "other sessions are open in this launcher · close them or press q";

/// `/launcher off` in a harness running alone.
pub const NOT_IN_LAUNCHER: &str = "not in a launcher";

/// `/launcher off` in a tile of a launcher started as one (`govrun
/// launch`), not grown from this terminal.
pub const STARTED_AS_LAUNCHER: &str = "started as the launcher · q quits";

/// After `/launcher off`: the launcher let go of this terminal.
pub const LAUNCHER_OFF: &str = "launcher off · this terminal shows the session alone";

/// `/launcher off`: asks the launcher this harness grew into (`grown`)
/// to let go of the terminal. Returns true when it will, and the line to
/// show otherwise (`tile`: a tile of a launcher started as one).
pub fn launcher_off(
    grown: Option<&mut (dyn Grown + 'static)>,
    tile: bool,
) -> (bool, Option<String>) {
    match grown {
        Some(g) => match g.release() {
            Ok(true) => (true, None),
            Ok(false) => (false, Some(OTHERS_OPEN.to_string())),
            Err(e) => (false, Some(format!("launcher: {e}"))),
        },
        None if tile => (false, Some(STARTED_AS_LAUNCHER.to_string())),
        None => (false, Some(NOT_IN_LAUNCHER.to_string())),
    }
}

/// `/launcher status` for each mode this terminal can be in: grown into
/// the launcher, a tile of a launcher started as one, or the harness
/// alone.
pub fn launcher_status(grown: bool, tile: bool) -> &'static str {
    if grown {
        "launcher · grown from this harness · /launcher off goes back to the harness alone"
    } else if tile {
        "launcher · started as the launcher · q quits"
    } else {
        "harness only · /launcher on grows this terminal into the launcher"
    }
}

pub use govrun_tui::brand::{APP_CONNECTED_LINE, APP_LOST_LINE};

/// `/launcher` inside a launcher tile: the launcher is already here.
pub const IN_LAUNCHER: &str = "this is the launcher · Ctrl-G then n adds a session beside this one";

impl Setup {
    /// A setup with the defaults: writes to `audit`, no colour, no mascot,
    /// the default summarizer time limit.
    pub fn new(args: HarnessArgs, audit: LocalAudit, providers: ProviderFactory) -> Setup {
        Setup {
            args,
            audit,
            sink: None,
            providers,
            connection: govrun_app::Connection::NotConnected,
            link: None,
            standalone: false,
            color: false,
            mascot: false,
            animate: false,
            launcher: false,
            version: String::new(),
            summary_timeout: wiring::SUMMARY_TIMEOUT,
            opening_note: None,
            grow: None,
            budget: None,
            limit_wait: None,
            idle_limit: None,
            remote: None,
            remote_channel: None,
            decisions: None,
            user_config: None,
            images: None,
            notifier: None,
        }
    }
}

/// The user config's `[images]` (a config that does not read: the
/// defaults).
pub fn image_config_from_user() -> govrun_agent::images::ImageConfig {
    govrun_core::config::user_images()
        .map(|c| govrun_agent::images::ImageConfig::from(&c))
        .unwrap_or_default()
}

/// The limit-wait settings a run uses: `given` (a test's) or the user's
/// `[limits]`, then `--resume-on-reset`. A `[limits]` that does not read
/// keeps the defaults and says why.
pub fn limit_wait_for(
    given: Option<govrun_core::limits::LimitWait>,
    flag: Option<bool>,
) -> (govrun_core::limits::LimitWait, Option<String>) {
    let (mut w, why) = match given {
        Some(w) => (w, None),
        None => match govrun_core::config::user_limit_wait() {
            Ok(w) => (w, None),
            Err(e) => (
                Default::default(),
                Some(format!("limits: {e} · using the defaults")),
            ),
        },
    };
    if let Some(on) = flag {
        w.enabled = on;
    }
    (w, why)
}

enum Cmd {
    Turn(String, CancellationToken),
    /// Attachments for the next turn (sent just before its `Turn`).
    Images(Vec<govrun_agent::images::StagedImage>),
    /// `!<command>` while idle: run it for the user.
    Run(String, CancellationToken),
    /// `/goal`: the proof after a turn, the check command when the goal
    /// has one (run as the agent's `bash` call). A `GoalProof` and a
    /// `RunDone` answer it.
    GoalCheck(Option<String>, CancellationToken),
    Compact,
    Model(String),
    /// `/model cost update|reset`: the model in use takes its prices from
    /// the user config again, from the next call.
    Reprice,
    /// `/mode`: `true` enforces.
    Mode(bool),
    /// `/budget <usd>|off`: this session's limit (`None`: no limit), and
    /// the change for the audit's flag row (old and new limit). Applied
    /// onto the agent's budget as it stands (a `/resume` rebased it).
    Budget(Option<u64>, (String, String)),
    /// `/auto on|off`, `/manual`: auto-approve for the rest of the session.
    Auto(bool),
    /// `/effort`: the level from the next call, this session only.
    Effort(Option<govrun_provider::Effort>),
    /// `/compact dry`: the plan, nothing applied.
    CompactDry,
    /// `/compact keep <topic>`.
    CompactKeep(String),
    /// `/compact auto`, `auto on|off|<N>%`, with `--save`.
    AutoCompact(slash::AutoArg, bool),
    /// After `/learn apply`: rebuild L1 at the next turn.
    RefreshPrefix,
    /// `/resume` from the list: this session log, in this pane.
    Resume(PathBuf),
    /// `x x` on a `/notes` row: the agent clears that note.
    ClearNote(String),
    /// `/learn deep`, confirmed: one audited model call over the report.
    LearnDeep,
    /// `/permissions`: list (`None`), or set one tool's setting.
    Permissions(Option<(String, slash::PermArg)>),
    /// `/clear`: end this session and begin a fresh one as `new_task`.
    Clear(ClearPlan),
    /// `/rewind <n>`: go back to before turn n.
    Rewind(rewind::RewindPlan),
    /// `/cd <path>`, confirmed by the user: end this session and begin a
    /// fresh one in another folder.
    Cd(CdPlan),
    Quit,
}

/// What `/clear` hands the loop: the new task, the agent's name for its
/// `TaskStarted`, the old task's counts for its `TaskFinished`, and the
/// session socket, moved to the new task before it is recorded.
#[derive(Debug, Clone)]
struct ClearPlan {
    new_task: Uuid,
    name: String,
    files: u32,
    flags: u32,
    screens: Option<Arc<screens::Screens>>,
}

/// What `/cd` hands the loop: [`ClearPlan`]'s fields, the folder the new
/// session works in (canonical, confirmed by the user), and where the
/// loop leaves the new session's memory and team views for the harness.
struct CdPlan {
    new_task: Uuid,
    name: String,
    files: u32,
    flags: u32,
    screens: Option<Arc<screens::Screens>>,
    workspace: PathBuf,
    views: cd::CdSlot,
}

/// A prepared session: the loop on a runtime, the pane state, and the
/// channels between them.
pub struct Harness {
    pub pane: PaneState,
    pub task_id: Uuid,
    /// The agent's name as the audit's `task_started` records it (`repo`,
    /// or the prompt's first words): the exit line says it.
    pub name: String,
    /// The live link to the app: retries discovery while none answers.
    link: govrun_app::AppLink,
    /// When the pane last learned whether the app is installed.
    app_checked: std::time::Instant,
    runtime: tokio::runtime::Runtime,
    events: Receiver<observer::Stamped>,
    events_tx: observer::EventTx,
    cmds: tmpsc::UnboundedSender<Cmd>,
    cancel: Arc<Mutex<CancellationToken>>,
    /// The running agent's ask handle (a `/mode` switch replaces it).
    asks: Arc<Mutex<AskHandle>>,
    /// The running agent's gate (a rebuild replaces it): what raised an
    /// ask, and `s` and `p` on one.
    gate: GateSlot,
    /// The project rule `p` showed, by ask id, until `y` or Enter.
    rule_shown: Option<(String, remember::ProjectEdit)>,
    worker: Option<tokio::task::JoinHandle<Agent>>,
    facts: wiring::FactsView,
    memory: wiring::MemoryView,
    workspace: PathBuf,
    audit: LocalAudit,
    sink: Arc<dyn AuditSink>,
    standalone: bool,
    summary_cost: Arc<AtomicU64>,
    /// Commands sent outside a turn, not answered yet.
    awaiting: u32,
    /// The session's team (`/agents`, `/run`, plan and child asks).
    team: Option<govrun_team::Team>,
    /// The session's jobs (`/jobs`), shared with every rebuilt agent.
    jobs: govrun_tools::tools::job::Jobs,
    /// The session's hooks and MCP servers (`/hooks`, `/mcp`); replaced
    /// when the agent is rebuilt.
    extensions: ExtSlot,
    /// When the folder and branch under the input were last read.
    place_at: Option<std::time::Instant>,
    /// A `/gc` review waiting for y/n answers.
    gc: Option<gc::GcReview>,
    /// The session socket and the screens attached through it (set while
    /// the terminal loop runs).
    pub screens: Option<Arc<screens::Screens>>,
    /// Opens terminal windows (`/launcher`); a dry run in tests.
    pub windows: govrun_engines::window::Spawner,
    /// A launcher tile's harness whose launcher closed while another
    /// screen kept it running: it records its own finish, as standalone.
    pub adopted: bool,
    /// A queue run: nobody is here to clear for.
    unattended: bool,
    /// The bell and the desktop notification (`[notify]`); off in a tile.
    notify: notify::Notify,
    /// `/voice`: the microphone, the model, the jobs ([`voice`]).
    voice: voice::VoiceRt,
    /// `[limits] idle_minutes`: the idle limit for unattended tasks.
    idle_cfg: Option<Duration>,
    /// `/limit idle`: this session's own idle limit (`Some(None)` is off),
    /// which wins over the config's.
    idle_session: Option<Option<Duration>>,
    /// When the session last showed activity (an event, an answer, input).
    last_activity: std::time::Instant,
    /// The idle limit already stopped the running turn.
    idle_fired: bool,
    /// When the current turn began: only jobs it started or read count
    /// as its activity.
    turn_began: std::time::Instant,
    /// Plain `govrun`: how this harness grows into the launcher in its own
    /// terminal (see [`Setup::grow`]).
    pub grow: Option<Grow>,
    /// `n n` or `/launcher` asked to grow; the terminal loop does it.
    grow_wanted: bool,
    /// The launcher this harness grew into, while it runs.
    grown: Option<Box<dyn Grown>>,
    /// `/launcher off` was answered yes: the launcher closes, and the
    /// line this terminal shows when it takes the terminal back says so.
    releasing: bool,
    /// Ctrl-C and Ctrl-\ held off while the terminal is the launcher's
    /// (it is not in raw mode for a moment): the session must not die of
    /// them.
    #[cfg(unix)]
    held_signals: Vec<signal_hook::SigId>,
    /// Ends the session within three seconds of a hang-up or a TERM,
    /// even when the loop is stuck (set while the loop runs).
    end_watch: Option<lifecycle::EndWatch>,
    /// The session ended on a hang-up, a TERM or a closed console: the
    /// clean end has seconds, not the quit's ten.
    signalled: bool,
    /// The terminal hung up: nothing more is written to it (no restore,
    /// no exit lines), so no write can block the end.
    tty_gone: bool,
    /// The terminal's size (a fixed size in tests).
    pub term_size: fn() -> Option<(u16, u16)>,
    /// `/undo` of a file changed since the agent wrote it, waiting for y
    /// or n.
    undo_pending: Option<govrun_tools::checkpoint::Checkpoint>,
    /// Where each turn of this run began, for `/rewind`.
    turn_marks: Vec<rewind::RewindMark>,
    /// A `key_command` running off the UI thread for a picked model: the
    /// model, and the signal that it finished.
    key_run: Option<(String, std::sync::mpsc::Receiver<()>)>,
    /// A Bedrock availability check running off the UI thread
    /// ([`access`]): the model, whether the answer switches to it (false
    /// for the session's start, already on it), and the answer.
    access_run: Option<(
        String,
        bool,
        std::sync::mpsc::Receiver<govrun_provider::Access>,
    )>,
    /// The availability check; `None` is the real one
    /// ([`wiring::bedrock_access`]).
    pub access_check: Option<access::AccessCheck>,
    /// `/prices` reading the price file off the UI thread.
    prices_run: Option<std::sync::mpsc::Receiver<Result<prices_cli::Prepared, String>>>,
    /// The table shown and not yet applied or skipped.
    prices_pending: Option<prices_cli::Prepared>,
    /// The factory the session's calls are built with: the key check
    /// builds its provider from it (same endpoint, pin, TLS and key).
    key_providers: Option<ProviderFactory>,
    /// The start model's entry: the first key check's target.
    key_start: Option<govrun_provider::ModelInfo>,
    /// A key check running off the UI thread ([`Harness::start_key_check`]).
    key_check_run: Option<KeyCheckRun>,
    /// A message sent while the key check ran: it goes once the check
    /// ends, unless the key was rejected.
    key_held: Option<String>,
    /// Keys the vendor took this session, by variable and a hash of the
    /// value ([`key_seen`], never the key): the same key is not asked
    /// again, a new key for the same variable is.
    keys_ok: std::collections::BTreeSet<String>,
    /// The start's key is not settled yet (checked and rejected, or being
    /// checked): a rejected key's card quits on Esc until one is taken.
    key_start_open: bool,
    /// `/add-dir`'s folder (canonical), waiting for y or n.
    add_dir_pending: Option<PathBuf>,
    /// `/cd`'s path as typed and the folder it resolved to (canonical),
    /// waiting for y or n: resolved again on y, and must match.
    cd_pending: Option<(String, PathBuf)>,
    /// A scripted run ([`run_child_with`]): `/cd` is refused.
    scripted: bool,
    /// Where the loop leaves a `/cd` session's memory and team views.
    cd_views: cd::CdSlot,
    /// The session's first message: the task `/cost` and `/precedent`
    /// look up past tasks for.
    first_task: Option<String>,
    /// The session's task queue (`/queue`).
    pub queue: queue::Queue,
    /// The session's goal (`/goal`) and its loop.
    pub goal: goal::Run,
    /// The session's schedules (`/schedule-task`).
    pub schedule: schedule::Book,
    /// The learning record's side of the session.
    pub learning: learning::Live,
    /// The board `goal_done` writes; shared with every agent build.
    goal_board: govrun_agent::goal_tool::GoalSlot,
    /// The clipboard `/copy` and `y` use; `None` is the system's (tests
    /// set their own so a run never touches the user's clipboard).
    pub clipboard: Option<Box<dyn copy::ClipboardIo + Send>>,
    /// `[remote]`: asks posted to the user's phone and their answers.
    remote: remote::RemoteState,
    /// Builds the decision model's client from its catalog row.
    decision_factory: wiring::DecisionFactory,
    /// The decision model beside the LLM, when one is picked and its
    /// client stands: `/decide test` and, through [`Harness::routing`],
    /// the gate's asks.
    decision: Option<Arc<dyn govrun_provider::DecisionModel>>,
    /// The decision slot as every gate of the session reads it: the model,
    /// the user's delegation for it, the repository's veto, and whether a
    /// model the repository named waits for the user's confirmation.
    routing: govrun_govern::DecisionRouting,
    /// The user's config file the decision slot reads and saves (a test
    /// points it at a temporary file).
    user_config: Option<PathBuf>,
    /// The LLM the decision slot last checked the offline profile for.
    decision_llm: String,
    /// Notes the model reads at its next step: a `/decide` answer goes
    /// here as its `decided:` line.
    notes: govrun_agent::NoteQueue,
    /// What `/decide` can be about, as the loop last read it.
    decide_ctx: Arc<Mutex<govrun_agent::DecideContext>>,
    /// A `/decide … @paste` waiting for its state: the next paste.
    decide_paste: Option<slash::DecideArg>,
    /// The header last said the decision model is unavailable.
    decision_unavailable: bool,
    /// Whether the model in use takes images (the loop keeps it current).
    model_images: attach::ModelImages,
    /// The user config's `[images]`.
    image_cfg: govrun_agent::images::ImageConfig,
    /// `@image` paths still to attach, the message waiting for them, and
    /// the outside path an ask waits on.
    attach_flow: Option<attach::AttachFlow>,
    /// Paths outside the start folder the user allowed this session.
    attach_allowed: std::collections::HashSet<PathBuf>,
    /// Clipboard images saved this session (their file names).
    clip_count: u32,
    /// Attachment jobs running off the UI thread (each counted in
    /// `awaiting`).
    attach_jobs: Vec<std::sync::mpsc::Receiver<attach::JobDone>>,
}

/// The drawer as the host set it for this run (`GOVRUN_DRAWER`), if it did.
fn drawer_for_this_run() -> Option<bool> {
    let value = std::env::var(govrun_core::config::DRAWER_VAR).ok();
    govrun_core::config::drawer_override(value.as_deref())
}

/// `[ui] governance = "open"` or `"closed"` in the user's config at
/// `path`, edited in place (comments and other keys kept).
pub fn remember_governance(path: &std::path::Path, open: bool) -> Result<(), String> {
    setup::update_toml_file(
        path,
        "",
        "ui",
        &[("governance", govrun_core::config::governance_word(open))],
    )
}

/// The session total `shown` against the audit's spend rows: this task's
/// (`events`) and every subagent's at any depth (read through `read`).
/// `Some(line)` for the warning row when they differ by more than
/// rounding.
pub fn spend_check(
    shown: u64,
    events: &[govrun_core::Event],
    read: &dyn Fn(Uuid) -> Vec<govrun_core::Event>,
) -> Option<String> {
    use govrun_core::subspend;
    let children = subspend::subagent_rows(events, read);
    let rows = children
        .iter()
        .map(|c| c.calls)
        .fold(subspend::task_rows(events).1, usize::saturating_add);
    subspend::mismatch(shown, subspend::session_micro(events, &children), rows)
}

/// Spend outside the agent's own calls that its budget counts: the
/// summarizer's and every subagent's, and what live subagents still hold
/// of their shares.
fn outside_spend(
    summary_cost: Arc<AtomicU64>,
    team: Option<govrun_team::Team>,
) -> govrun_agent::OutsideSpend {
    let held = team.clone();
    govrun_agent::OutsideSpend {
        other: Arc::new(move || summary_cost.load(Ordering::Relaxed)),
        children: Arc::new(move || team.as_ref().map_or(0, |t| t.children_cost())),
        reserved: Arc::new(move || held.as_ref().map_or(0, |t| t.children_reserved())),
    }
}

/// What a rebuilt agent keeps from the one it replaces: the spend budget,
/// the spend counted outside it, and the savings ledger.
fn carry_over(old: &Agent, new: &mut Agent) {
    new.set_spend_budget(old.spend_budget());
    new.carry_images(old);
    if let Some(f) = old.outside_spend() {
        new.set_outside_spend(f);
    }
    new.set_savings_handle(old.savings_handle());
}

/// [`carry_over`] for a mid-session `/resume` into another session: the
/// spend of the session left stays in this session's budget (carried),
/// and the savings are the resumed session's own as its audit recorded
/// them (`savings`), not the ones left behind. The month is based again
/// once the agent stands ([`rebase_month`]).
fn carry_over_resume(old: &Agent, new: &mut Agent, savings: govrun_core::savings::SavingsLedger) {
    let mut b = old.spend_budget();
    b.carried = b.carried.saturating_add(old.session_cost());
    new.set_spend_budget(b);
    new.carry_images(old);
    if let Some(f) = old.outside_spend() {
        new.set_outside_spend(f);
    }
    new.set_savings_handle(Arc::new(Mutex::new(savings)));
}

/// The savings the session at `session` recorded under its task id (the
/// log's name) in the audit folder `dir`, marked as written so none is
/// written twice; empty when there are none.
pub fn recorded_savings(
    dir: &std::path::Path,
    session: &std::path::Path,
) -> govrun_core::savings::SavingsLedger {
    let id = session
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| Uuid::parse_str(s).ok());
    let mut l = match id {
        Some(id) => govrun_core::savings::SavingsLedger::from_events(
            &LocalAudit::existing(dir).read_task(id).unwrap_or_default(),
        ),
        None => Default::default(),
    };
    l.mark_flushed();
    l
}

/// The spend budget for a session: the user's limits (`user`, an error
/// read from the config says so in the returned note), tightened by the
/// policy's, the month based on the audit folder `audit_dir` while the
/// session has spent `spent_now` (a resumed session's earlier calls are
/// already in the audit). The notes go in the transcript.
pub fn spend_budget(
    user: Result<govrun_core::budget::Limits, String>,
    policy: govrun_core::budget::Limits,
    audit_dir: Option<&std::path::Path>,
    spent_now: u64,
) -> (govrun_core::budget::SpendBudget, Vec<String>) {
    let mut notes = Vec::new();
    let user = user.unwrap_or_else(|e| {
        notes.push(format!("budget: {e} · no user budget this session"));
        Default::default()
    });
    let mut b = govrun_core::budget::SpendBudget::new(user, policy, 0);
    rebase_month(&mut b, audit_dir, spent_now);
    notes.extend(b.month_note());
    (b, notes)
}

/// Bases the month limit (when on) on this machine's audit files now.
pub fn rebase_month(
    b: &mut govrun_core::budget::SpendBudget,
    audit_dir: Option<&std::path::Path>,
    spent_now: u64,
) {
    if b.month_limit().is_none() {
        return;
    }
    let since = month::month_start(chrono::Local::now());
    let m = match audit_dir {
        Some(d) => month::month_totals(d, since, None),
        None => month::MonthTotals {
            unreadable: u32::MAX,
            ..Default::default()
        },
    };
    b.rebase_month(m.spend_micro_usd, spent_now, m.unreadable);
}

/// A failure as the audit's `task_finished.error` and the exit line's
/// reason: its first non-empty line, secrets redacted, cut to 80 columns
/// (`…` when cut); `None` when there is no text.
pub fn failure_error(text: &str) -> Option<String> {
    use unicode_width::UnicodeWidthChar;
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (line, _) = govrun_core::secrets::redact(line);
    let line = govrun_tui::sanitize(&line);
    if unicode_width::UnicodeWidthStr::width(line.as_str()) <= 80 {
        return Some(line);
    }
    let mut out = String::new();
    let mut w = 0;
    for c in line.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw > 79 {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push_str(govrun_tui::glyph("…", "~"));
    Some(out)
}

/// `TaskFinished{failed}` written straight to the sink: the standalone
/// path's close for errors after `TaskStarted`, when no gate is left.
/// `error` is the failure's text ([`failure_error`] keeps its first line).
pub fn record_failed(sink: &dyn AuditSink, task_id: Uuid, error: Option<&str>) {
    let error = error.and_then(failure_error);
    let _ = sink.append(&Event {
        prev: None,
        id: Uuid::new_v4(),
        task_id,
        at: chrono::Utc::now(),
        kind: EventKind::TaskFinished {
            cost_usd: 0.0,
            files_changed: 0,
            flags: 0,
            exit_code: None,
            reason: Some(FinishReason::Failed),
            error,
        },
    });
}

/// `r`, closing the task as failed first when it is an error after a
/// standalone `TaskStarted`.
pub fn started_or_failed<T>(
    r: Result<T, String>,
    sink: &dyn AuditSink,
    task_id: Uuid,
    standalone: bool,
) -> Result<T, String> {
    if let Err(e) = &r
        && standalone
    {
        record_failed(sink, task_id, Some(e));
    }
    r
}

/// Builds the session and starts the loop. `--resume` is resolved first;
/// standalone then records `TaskStarted`, and any error after it closes
/// the task as failed. Every run records the guidance it loaded.
pub fn prepare(setup: Setup) -> Result<Harness, String> {
    let task_id = setup.args.task.unwrap_or_else(Uuid::new_v4);
    let model = setup
        .args
        .model
        .clone()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| govrun_core::NATIVE_DEFAULT_MODEL.to_string());
    let workspace = setup.args.cwd.clone();
    // Checkpoints go with their session: a folder whose session log was
    // pruned, untouched for a day, is removed.
    govrun_tools::checkpoint::prune_orphans(&workspace, std::time::Duration::from_secs(86_400));
    // Receipts go with their session log too, and so does spilled output.
    receipt::prune_orphans(&workspace);
    govrun_context::spill::prune_orphans(&workspace, std::time::Duration::from_secs(86_400));
    let resume = match &setup.args.resume {
        Some(id) => Some(session::find(&workspace, id)?.path),
        None => None,
    };
    let resumed_from = resume.clone();
    let link = setup
        .link
        .clone()
        .unwrap_or_else(|| govrun_app::AppLink::fixed(setup.connection.clone()));
    let (tx, rx) = observer::channel();
    // Every row also goes to the app's tool-call audit while one answers,
    // and each destination row to the drawer's Egress list.
    let sink: Arc<dyn AuditSink> = Arc::new(observer::EgressTap::new(
        Arc::new(app_audit::AppAuditSink::new(
            setup
                .sink
                .clone()
                .unwrap_or_else(|| Arc::new(setup.audit.clone())),
            link.clone(),
        )),
        tx.clone(),
    ));
    let observer = Arc::new(ChannelObserver::new(tx.clone()));
    let cancel = Arc::new(Mutex::new(CancellationToken::new()));
    let (limit_wait, limit_note) = limit_wait_for(setup.limit_wait, setup.args.resume_on_reset);
    if let Some(l) = limit_note {
        let _ = tx.send(PaneEvent::Info(l));
    }
    let idle_cfg = match setup.idle_limit {
        Some(v) => v,
        None => govrun_core::config::user_idle_limit().unwrap_or_else(|e| {
            let _ = tx.send(PaneEvent::Info(format!("{e} · using the default")));
            Some(Duration::from_secs(
                govrun_core::limits::DEFAULT_IDLE_MINUTES * 60,
            ))
        }),
    };
    let input = wiring::BuildInput {
        workspace: workspace.clone(),
        user_config: setup.user_config.clone(),
        model: model.clone(),
        enforce: setup.args.enforce,
        auto_approve: setup.args.auto,
        manual: setup.args.manual,
        user_auto: setup.args.user_auto,
        auto_fallback: setup.args.auto_fallback,
        child: false,
        task_id,
        audit: sink.clone(),
        connection: setup.connection.clone(),
        link: Some(link.clone()),
        observer,
        providers: setup.providers.clone(),
        cancel: cancel.clone(),
        summary_timeout: setup.summary_timeout,
        mode: None,
        summary_cost: None,
        team: wiring::TeamSetup::New,
        permissions: Default::default(),
        limit_wait,
        decision: govrun_govern::DecisionRouting::default(),
        goal: Default::default(),
        jobs: Default::default(),
        remember: None,
    };
    let key_providers = input.providers.clone();
    let routing = input.decision.clone();
    let goal_board = input.goal.clone();
    let jobs = input.jobs.clone();
    let built = wiring::build(input.clone())?;
    let wiring::Built {
        mut cfg,
        deps,
        providers,
        summarizers,
        summary_cost,
        facts,
        memory,
        mode,
        model: info,
        policy,
        guides,
        policy_warnings,
        team,
        extensions,
    } = built;
    let extensions: ExtSlot = Arc::new(Mutex::new(extensions));
    // `--effort` wins over `[model] effort` for the run.
    if setup.args.effort.is_some() {
        cfg.effort = setup.args.effort;
    }

    let standalone = setup.standalone;
    let connected = matches!(setup.connection, govrun_app::Connection::Connected(_));
    let agent_name =
        govrun_core::given_agent_name(setup.args.name.as_deref()).unwrap_or_else(|| {
            govrun_core::default_agent_name(
                setup.args.prompt.as_deref(),
                &workspace.display().to_string(),
            )
        });
    if standalone {
        // The session this run belongs to: a resumed log's, else the new
        // one named after this task.
        let session_id = resume
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .map_or_else(|| task_id.to_string(), str::to_string);
        deps.gate.task_started_in(
            &info.id,
            &workspace.display().to_string(),
            std::process::id(),
            Some(agent_name.clone()),
            Some(session_id),
        );
    }
    for (source, tokens) in &guides {
        deps.gate.guide_applied(source, *tokens);
    }

    let runtime = started_or_failed(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("starting the runtime: {e}")),
        sink.as_ref(),
        task_id,
        standalone,
    )?;
    let agent = started_or_failed(
        runtime
            .block_on(async {
                match resume {
                    Some(path) => Agent::resume(cfg, deps, &path).await,
                    None => Agent::from_deps(cfg, deps),
                }
            })
            .map_err(|e| e.to_string()),
        sink.as_ref(),
        task_id,
        standalone,
    )?;

    // The spend budget: the user's `[budget]`, tightened by the policy's;
    // the month counts this machine's audit files. Set before the team
    // binds, so a child's share comes out of what is left.
    let mut agent = agent;
    let user_limits = match setup.budget {
        Some(l) => Ok(l),
        None => govrun_core::config::user_budget(),
    };
    agent.set_outside_spend(outside_spend(summary_cost.clone(), team.clone()));
    // A resumed session's earlier calls are in the audit already: the
    // month counts them there, this month's only.
    let (budget, budget_notes) = spend_budget(
        user_limits,
        policy.budget,
        Some(setup.audit.dir()),
        agent.budget_spent(),
    );
    agent.set_spend_budget(budget);
    // `[images]`: a test passes its own, else the user config's.
    agent.set_image_config(match setup.images {
        Some(c) => c,
        None => image_config_from_user(),
    });
    // A resumed session shows what it recorded saving before.
    if let Some(path) = &resumed_from {
        agent.set_savings_handle(Arc::new(Mutex::new(recorded_savings(
            setup.audit.dir(),
            path,
        ))));
    }
    // The team's mailbox and root view: bound before the first turn.
    if let Some(t) = &team {
        t.bind(&mut agent);
    }
    // A resumed session restores its logged level; the flag still wins.
    if setup.args.effort.is_some() {
        agent.set_effort(setup.args.effort);
    }
    // The precedent recall runs once per new task, inside the agent: its
    // block goes into L1, its rows to `/precedent`.
    install_precedent(&mut agent, &tx, &cancel);
    // Lines typed while a turn runs reach it at its next step.
    let steer = govrun_agent::SteerQueue::new();
    agent.add_incoming(Arc::new(steer.clone()));
    // Notes the model reads at its next step (`decided: …` from `/decide`).
    let notes = govrun_agent::NoteQueue::new();
    agent.add_incoming(Arc::new(notes.clone()));
    let session = agent
        .session()
        .path()
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| task_id.to_string());
    // Hosted in the launcher's tile beside its governance column: the
    // full-screen pane (drawer, overlays), one status line, a compact
    // welcome. The launcher still records the task's start and finish.
    let hosted = !standalone && hosted_env(&|k| std::env::var(k).ok());
    let mut pane = PaneState::new(PaneInfo {
        model: info.id.clone(),
        enforced: mode == Mode::Enforce,
        standalone: standalone || hosted,
        session,
        color: setup.color,
        mascot: setup.mascot,
        animate: setup.animate,
        shift_enter: false,
        mascot_mode: if setup.color {
            govrun_mascot::auto_mode()
        } else {
            govrun_mascot::ColorMode::None
        },
        version: setup.version.clone(),
        connected,
        app_installed: link.state() != govrun_app::AppState::NotInstalled,
        app_configured: connected || app_configured(),
        hosted,
        tile: hosted || hosted_hint_env(&|k| std::env::var(k).ok()),
        window: info.context_window,
        brief: workspace.join(wiring::BRIEF_PATH).exists(),
        launcher: setup.launcher,
        colors16: setup.color && govrun_tui::sixteen_colors(&|k| std::env::var(k).ok()),
        caps: Some(govrun_tui::term_caps()),
    });
    pane.opening_note = setup.opening_note.clone();
    pane.files_root = Some(workspace.clone());
    pane.load_history();
    // This process takes the session's checkpoints; another holding them
    // turns `/undo` off here, said once.
    if let Some(store) = agent.toolbox().fence().checkpoints()
        && !store.claim()
    {
        pane.items.push(pane::Item::Info(
            govrun_tools::checkpoint::HELD_ELSEWHERE.to_string(),
        ));
    }
    let (auto_on, auto_from) = wiring::resolve_auto(
        setup.args.manual,
        setup.args.auto,
        setup.args.user_auto,
        policy.auto_approve,
        setup.args.auto_fallback,
    );
    pane.auto_approve = auto_on;
    // One line under the welcome: on by default, or off for this run.
    match (auto_on, auto_from) {
        (true, wiring::AutoFrom::Fallback | wiring::AutoFrom::User) => pane
            .items
            .push(pane::Item::Info(full::AUTO_DEFAULT_LINE.to_string())),
        (false, wiring::AutoFrom::Manual) => pane
            .items
            .push(pane::Item::Info(full::MANUAL_LINE.to_string())),
        _ => {}
    }
    pane.mouse_off = govrun_core::config::mouse_released_at(setup.user_config.as_deref());
    // Unset: quiet while the drawer shows, rows without it. A saved
    // choice (or a value that is not one) is final.
    match govrun_core::config::transcript_choice(setup.user_config.as_deref()) {
        Ok(Some(rows)) => pane.transcript_rows = rows,
        Ok(None) => pane.transcript_auto = true,
        Err(why) => pane.items.push(pane::Item::Info(pane::shown(&why))),
    }
    pane.steer = steer.clone();
    pane.context_line = agent.context_line();
    pane.totals = totals(&agent, &facts, &summary_cost);
    // A level set at start (flag or policy) shows on the welcome line.
    if agent.effort().is_some() {
        pane.start_effort = agent.effort_status();
    }
    pane.turn = agent.turns_run();
    // The next turn takes the ledger's number: after a rewound session's
    // resume it is lower than the turns run, which stay for the totals.
    pane.rewound_to = Some(agent.ledger().current_turn() + 1);
    // A resumed session shows its last turns again (the model's history
    // was restored by the resume; these are for the eye only).
    let replay_turns = agent.turns_run() as usize;
    if let Some(e) = resumed_from
        .as_deref()
        .and_then(|p| session::replay_from(p, replay_turns))
    {
        pane.apply(e);
    }
    for (source, tokens) in &guides {
        pane.items.push(pane::Item::Note(
            govrun_agent::NoteKind::Guide,
            format!("{source} · {tokens} tokens"),
        ));
    }
    // Once per session, at the welcome: a model small for tool use.
    pane.small_model_notice(wiring::small_model_note(
        &info,
        wiring::model_parameters(&info),
    ));
    for w in policy_warnings {
        pane.items.push(pane::Item::Note(
            govrun_agent::NoteKind::Flag,
            format!("policy: {w}"),
        ));
    }
    // The model or provider the repository's policy names, until the user
    // confirms it for this repository: the user's own model runs.
    if let Some(line) = setup::Choice::load(&workspace).proposal_line() {
        pane.items
            .push(pane::Item::Note(govrun_agent::NoteKind::Flag, line));
    }
    // A repository's proposed hosts and floor acknowledgements, until
    // the user confirms them for this repository.
    if let Some(line) = agent
        .gate()
        .policy()
        .proposals_line(agent.gate().repo_confirmed())
    {
        pane.items
            .push(pane::Item::Note(govrun_agent::NoteKind::Flag, line));
    }
    for n in budget_notes {
        pane.items
            .push(pane::Item::Note(govrun_agent::NoteKind::Budget, n));
    }

    let asks = Arc::new(Mutex::new(agent.ask_handle()));
    let gate: GateSlot = Arc::new(Mutex::new(agent.gate_handle()));
    let (cmd_tx, cmd_rx) = tmpsc::unbounded_channel();
    let decide_ctx = Arc::new(Mutex::new(agent.decide_context()));
    let model_images = attach::ModelImages::default();
    model_images.publish(&agent);
    let image_cfg = agent.image_config();
    let image_cfg_enabled = image_cfg.enabled;
    let worker = runtime.spawn(run_worker(Worker {
        agent,
        extensions: extensions.clone(),
        cmds: cmd_rx,
        tx: tx.clone(),
        providers,
        summarizers,
        policy,
        facts: facts.clone(),
        summary_cost: summary_cost.clone(),
        rebuild: wiring::BuildInput {
            team: team
                .clone()
                .map_or(wiring::TeamSetup::Off, wiring::TeamSetup::Reuse),
            remember: Some(memory.remember.clone()),
            ..input
        },
        asks: asks.clone(),
        gate: gate.clone(),
        effort_flag: setup.args.effort,
        audit_dir: setup.audit.dir().to_path_buf(),
        steer,
        notes: notes.clone(),
        decide_ctx: decide_ctx.clone(),
        model_images: model_images.clone(),
    }));
    pane.model_images = Some((model_images.clone(), image_cfg_enabled));
    pane.team = team.clone().map(pane::TeamView);
    pane.jobs = Some(pane::JobsView(jobs.clone()));
    pane.mcp = Some(pane::McpView::new(extensions.clone()));
    // A server the agent added from an earlier session waits for the
    // user: the welcome names it and the command that approves it.
    if pane.opening_note.is_none() {
        pane.opening_note = extensions
            .lock()
            .ok()
            .and_then(|e| extensions::proposed_line(&e));
    }
    pane.search_keyless = extensions
        .lock()
        .map(|e| extensions::search_is_bare(&e))
        .unwrap_or(false);
    if let Some(t) = &team {
        t.set_idle_limit(idle_cfg);
    }
    // `[notify]`: off inside a tile (the app notifies), in a `--child` and
    // under `GOVRUN_NOTIFY=off`.
    let notify = if standalone && !pane.info.hosted && !pane.info.tile {
        let text = match &setup.user_config {
            Some(p) => std::fs::read_to_string(p).unwrap_or_default(),
            None => govrun_core::config::user_config_text(),
        };
        notify::Notify::new(
            notify::with_env(
                govrun_core::config::notify_from(&text),
                std::env::var(notify::NOTIFY_ENV).ok().as_deref(),
            ),
            setup.notifier,
            &notify::folder_name(&workspace),
        )
    } else {
        notify::Notify::off()
    };
    // `[voice]`: on as the user left it (the model must be there).
    let voice_rt = {
        let text = match &setup.user_config {
            Some(p) => std::fs::read_to_string(p).unwrap_or_default(),
            None => govrun_core::config::user_config_text(),
        };
        let v = govrun_core::config::voice_from(&text);
        pane.voice.on = v.enabled && govrun_voice::AVAILABLE && standalone;
        pane.voice.tap = v.tap();
        let mut rt = voice::VoiceRt::default();
        rt.auto_submit = v.auto_submit;
        rt
    };
    let key_start = info.clone();
    Ok(Harness {
        link: link.clone(),
        app_checked: std::time::Instant::now(),
        remote: remote::RemoteState::new(setup.remote, setup.remote_channel),
        first_task: None,
        queue: queue::Queue::default(),
        goal: goal::Run::default(),
        schedule: schedule::Book::default(),
        learning: learning::Live::default(),
        goal_board,
        clipboard: None,
        model_images,
        image_cfg,
        attach_flow: None,
        attach_allowed: Default::default(),
        clip_count: 0,
        attach_jobs: Vec::new(),
        team: team.clone(),
        jobs,
        extensions,
        place_at: None,
        gc: None,
        pane,
        task_id,
        name: agent_name,
        runtime,
        events: rx,
        events_tx: tx,
        cmds: cmd_tx,
        cancel,
        asks,
        gate,
        rule_shown: None,
        worker: Some(worker),
        facts,
        memory,
        workspace,
        audit: setup.audit,
        sink,
        standalone,
        summary_cost,
        awaiting: 0,
        screens: None,
        adopted: false,
        unattended: false,
        notify,
        voice: voice_rt,
        idle_cfg,
        idle_session: None,
        last_activity: std::time::Instant::now(),
        idle_fired: false,
        turn_began: std::time::Instant::now(),
        grow: setup.grow,
        grow_wanted: false,
        releasing: false,
        grown: None,
        #[cfg(unix)]
        held_signals: Vec::new(),
        end_watch: None,
        signalled: false,
        tty_gone: false,
        term_size: || crossterm::terminal::size().ok(),
        undo_pending: None,
        turn_marks: Vec::new(),
        key_run: None,
        access_run: None,
        access_check: None,
        prices_run: None,
        prices_pending: None,
        key_providers: Some(key_providers),
        key_start: Some(key_start),
        key_check_run: None,
        key_held: None,
        keys_ok: Default::default(),
        key_start_open: false,
        add_dir_pending: None,
        cd_pending: None,
        scripted: false,
        cd_views: Default::default(),
        decision_factory: setup
            .decisions
            .clone()
            .unwrap_or_else(wiring::decision_factory),
        decision: None,
        routing,
        user_config: setup.user_config.clone().or_else(setup::user_config_path),
        decision_llm: String::new(),
        notes,
        decide_ctx,
        decide_paste: None,
        decision_unavailable: false,
        #[cfg(not(test))]
        windows: govrun_engines::window::Spawner::real(),
        #[cfg(test)]
        windows: govrun_engines::window::Spawner::dry_run(),
    })
    .map(|mut h| {
        h.jobs_begin();
        h.start_decision(&info.id);
        // A resumed session keeps its goal.
        h.goal_load();
        h
    })
}

/// Where automatic compaction stands.
pub(crate) struct AutoPoint {
    pub on: bool,
    pub pct: u8,
    pub demote_pct: u8,
}

/// What `/compact auto ...` answers and changes.
pub(crate) struct AutoReply {
    pub line: String,
    pub set_on: Option<bool>,
    pub set_pct: Option<u8>,
}

/// `/compact auto`'s answer. `--save` writes the user config `[context]`
/// at `path` (never the repository policy); without it, this session only.
pub(crate) fn compact_auto_reply(
    cur: &AutoPoint,
    what: slash::AutoArg,
    save: bool,
    path: Option<&std::path::Path>,
) -> AutoReply {
    use slash::AutoArg;
    let demote = cur.demote_pct.min(cur.pct);
    let (mut line, set_on, set_pct) = match what {
        AutoArg::Show => {
            let line = if cur.on {
                format!(
                    "auto compaction: on at {}% of the window · large results move out from {demote}%",
                    cur.pct
                )
            } else {
                format!(
                    "auto compaction: off · large results still move out from {demote}% · near the window it compacts once · /compact auto on turns it back on"
                )
            };
            return AutoReply {
                line,
                set_on: None,
                set_pct: None,
            };
        }
        AutoArg::On => (
            format!("auto compaction on at {}% of the window", cur.pct),
            Some(true),
            None,
        ),
        AutoArg::Off => (
            "auto compaction off · the session stops at the window; /compact auto on turns it back on · near the window it still compacts once, with a notice, rather than fail the call".to_string(),
            Some(false),
            None,
        ),
        AutoArg::Pct(p) => {
            if !(govrun_context::SOFT_CAP_MIN..=govrun_context::SOFT_CAP_MAX).contains(&p) {
                return AutoReply {
                    line: format!(
                        "auto compaction takes {}–{}%, not {p}%",
                        govrun_context::SOFT_CAP_MIN,
                        govrun_context::SOFT_CAP_MAX
                    ),
                    set_on: None,
                    set_pct: None,
                };
            }
            let tail = if cur.on {
                ""
            } else {
                " · still off, /compact auto on turns it on"
            };
            (
                format!("auto compaction starts at {p}% of the window{tail}"),
                None,
                Some(p),
            )
        }
    };
    if save {
        let saved = match path {
            Some(p) => setup::update_context_file(p, set_on, set_pct),
            None => Err("no config folder".to_string()),
        };
        match saved {
            Ok(()) => line.push_str(" · saved to your config"),
            Err(e) => line.push_str(&format!(
                " · for this session, not saved: {}",
                pane::shown(&e)
            )),
        }
    }
    AutoReply {
        line,
        set_on,
        set_pct,
    }
}

fn totals(agent: &Agent, facts: &wiring::FactsView, summary_cost: &AtomicU64) -> Totals {
    Totals {
        cost_micro_usd: agent.session_cost() + summary_cost.load(Ordering::Relaxed),
        turns: agent.turns_run(),
        compactions: agent.compactions(),
        facts: facts().len(),
        model: agent.model().id.clone(),
        context_line: agent.context_line(),
        priced: wiring::priced(agent.model()),
        free: wiring::free(agent.model()),
        window: agent.model().context_window,
        soft_cap: agent.soft_cap(),
        effort: agent.effort(),
        effort_maps: observer::effort_mask(agent.provider().model()),
        cache_status: agent.cache_stats().status(),
        cache_drawer: agent.cache_stats().drawer(),
        strategy_line: agent.strategy_stats().drawer(),
        strategy_last: agent
            .strategy_stats()
            .last(10)
            .iter()
            .map(|e| {
                format!(
                    "turn {} · {} · {} · ≈ {} saved",
                    e.turn,
                    e.strategy.as_str(),
                    e.line,
                    govrun_core::tokens_k(e.saved)
                )
            })
            .collect(),
        notes: agent
            .notes()
            .notes()
            .iter()
            .map(|n| (n.key.clone().unwrap_or_default(), n.text.clone()))
            .collect(),
        savings: Box::new(agent.savings()),
        budget: agent.spend_budget(),
        budget_spent: agent.budget_spent(),
        summarizer_micro_usd: summary_cost.load(Ordering::Relaxed),
        children_micro_usd: agent.session_spend().children,
    }
}

/// The extensions of the agent now running, shared with the worker.
type ExtSlot = Arc<Mutex<extensions::Extensions>>;

/// The turn-end checkpoint: one score question, `done against the
/// task?`, to the session's decision model, on the user's task, the
/// agent's last 3 lines and the names of the files the turn changed.
/// Shown only (a muted line and the drawer's Decisions row); nothing acts
/// on it. No call without a callable model or with `[decision]
/// checkpoint = false`, unless `review` (review is on and the turn made a
/// `goal_done` claim on a goal with no check: the verdict is shown, and
/// who ends the goal does not change); a failure or a stop shows nothing.
async fn checkpoint(
    gate: Arc<govrun_govern::Gate>,
    task: &str,
    turn_text: &str,
    ctx: &govrun_agent::DecideContext,
    tx: &observer::EventTx,
    cancel: &CancellationToken,
    review: bool,
) {
    use govrun_govern::decided;
    let routing = gate.decision_routing();
    let model = routing
        .checkpoint_model()
        .or_else(|| review.then(|| routing.review_model()).flatten());
    let Some(model) = model else {
        return;
    };
    let mut task_text = task.to_string();
    if turn_text.trim() != task.trim() {
        task_text.push_str(&format!("\nthis turn: {}", turn_text.trim()));
    }
    let req = govrun_provider::DecisionRequest {
        model: model.model().to_string(),
        state: decided::checkpoint_state(&task_text, &ctx.transcript, &ctx.turn_files),
        questions: vec![decided::checkpoint_question()],
    };
    let wait = govrun_provider::DECISION_DEADLINE + Duration::from_secs(1);
    // A failure skips the checkpoint with one line; the LLM is untouched.
    let skipped = |reason: &str| {
        let _ = tx.send(PaneEvent::Info(format!("checkpoint skipped · {reason}")));
    };
    let resp = tokio::select! {
        r = tokio::time::timeout(wait, model.decide(&req)) => match r {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => {
                if let Some(line) = gate.decision_routing().failed(&e) {
                    let _ = tx.send(PaneEvent::Info(line));
                }
                skipped(&decided::reason(&e));
                return;
            }
            Err(_) => {
                if let Some(line) = gate.decision_routing().timed_out() {
                    let _ = tx.send(PaneEvent::Info(line));
                }
                skipped(decided::DEADLINE_REASON);
                return;
            }
        },
        _ = cancel.cancelled() => return,
    };
    gate.decision_asked(
        model.audit_route(),
        vec![decided::CHECKPOINT_ID.to_string()],
        &resp,
        decided::CHECKPOINT_PURPOSE,
    );
    let _ = tx.send(PaneEvent::Decision(pane::DecisionRow::from_parts(
        decided::CHECKPOINT_PURPOSE,
        &resp.audit_answers(),
        resp.cost_usd.unwrap_or(0.0),
        resp.latency_ms,
    )));
    let _ = tx.send(PaneEvent::CheckpointLevel(decided::checkpoint_score(&resp)));
    let _ = tx.send(PaneEvent::Note(
        govrun_agent::NoteKind::Decision,
        decided::checkpoint_line(&resp),
    ));
}

/// The status area's and the drawer's words while review is on.
pub const REVIEW_ON: &str = "review on";

/// `/decide review` while it is on, after the counts (see
/// [`review_on_line`]).
pub const REVIEW_ON_LINE: &str = "the agent asks the decision model before steps that act outside and before goal_done · the harness holds those steps until it has · its answers are advice only · /decide review off";

/// `/decide review` while it is on: `review on · 14 asked · 3 held · …`,
/// this session's consultations and held steps first.
pub fn review_on_line(asked: u32, held: u32) -> String {
    format!("{REVIEW_ON} · {asked} asked · {held} held · {REVIEW_ON_LINE}")
}

/// `/decide review` while it is off.
pub const REVIEW_OFF_LINE: &str =
    "review off · /decide review on has the agent check risky steps with the decision model";

/// `/decide review on` with no decision model.
pub const REVIEW_NEEDS_MODEL: &str = "review needs a decision model · /decide model picks one";

/// What `/decide` says with no decision model.
pub const DECIDE_NO_MODEL: &str = "no decision model: /decide model picks one";

/// A `/decide` state still to be read off the UI thread, or read.
enum DecideInput {
    State(govrun_provider::State, bool),
    File(PathBuf),
    Diff(PathBuf),
}

/// The file `/decide … @file <path>` names, inside the start folder.
fn decide_file(ws: &Path, path: &str) -> Result<PathBuf, String> {
    let joined = ws.join(path.trim());
    let canon = joined
        .canonicalize()
        .map_err(|e| format!("decide · {}: {e}", pane::shown(path)))?;
    let root = ws.canonicalize().unwrap_or_else(|_| ws.to_path_buf());
    if !canon.starts_with(&root) {
        return Err("decide · @file reads files inside the start folder only".to_string());
    }
    if !canon.is_file() {
        return Err(format!("decide · {} is not a file", pane::shown(path)));
    }
    // A key, a `.env`, credentials: never sent.
    if govrun_govern::floor::is_secret_file(&canon.to_string_lossy()) {
        return Err(format!(
            "decide: {} is a secret file, not sent",
            pane::shown(path)
        ));
    }
    Ok(canon)
}

/// The working tree's diff (`git diff`, no colour, no external diff
/// program), for `/decide … @diff`.
fn working_diff(ws: &Path) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(ws)
        .args(["--no-pager", "diff", "--no-color", "--no-ext-diff"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(pane::one_line(&String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The gate of the agent now running, shared with the worker.
type GateSlot = Arc<Mutex<Arc<govrun_govern::Gate>>>;

/// The notice while a key check runs (taken back when it ends).
const KEY_CHECKING: &str = "checking key";
/// The line for a second message, or a pick, while a key check runs.
const KEY_CHECK_BUSY: &str = "checking key, send after it";

/// `var` and a hash of the key a provider reads under it now: what
/// [`Harness`] remembers of a key the vendor took (the key itself is
/// never kept), so a different key for the same variable is checked.
fn key_seen(var: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    govrun_core::session_keys::env_var(var).hash(&mut h);
    format!("{var}:{:016x}", h.finish())
}

/// A key check running off the UI thread.
struct KeyCheckRun {
    /// The model whose key is checked.
    model: String,
    /// The vendor's name, as the card and the audit say it.
    provider: String,
    /// The key's variable.
    var: String,
    /// An answer that lets the key through switches to `model` (a pick);
    /// false for the session's start, already on it.
    switch: bool,
    rx: std::sync::mpsc::Receiver<govrun_provider::KeyCheck>,
}

struct Worker {
    agent: Agent,
    extensions: ExtSlot,
    cmds: tmpsc::UnboundedReceiver<Cmd>,
    tx: observer::EventTx,
    providers: ProviderFactory,
    summarizers: wiring::SummarizerFactory,
    policy: govrun_govern::Policy,
    facts: wiring::FactsView,
    summary_cost: Arc<AtomicU64>,
    /// What `/mode` rebuilds the agent from.
    rebuild: wiring::BuildInput,
    asks: Arc<Mutex<AskHandle>>,
    gate: GateSlot,
    /// `--effort`: wins on `/resume` as at start (flag, then the logged
    /// level, then the policy's).
    effort_flag: Option<govrun_provider::Effort>,
    /// The pane's steering queue: every rebuilt agent takes it too.
    steer: govrun_agent::SteerQueue,
    /// Notes for the model's next step (`/decide`): every rebuilt agent
    /// takes it too.
    notes: govrun_agent::NoteQueue,
    /// What `/decide` can be about, refreshed after every turn and run.
    decide_ctx: Arc<Mutex<govrun_agent::DecideContext>>,
    /// The audit folder: the month's spend and a resumed session's
    /// savings are read from it.
    audit_dir: PathBuf,
    /// Whether the model in use takes images, as the pane reads it.
    model_images: attach::ModelImages,
}

async fn run_worker(w: Worker) -> Agent {
    let Worker {
        agent,
        extensions,
        mut cmds,
        tx,
        providers,
        summarizers,
        policy,
        facts,
        summary_cost,
        rebuild,
        asks,
        gate,
        effort_flag,
        steer,
        notes,
        decide_ctx,
        audit_dir,
        model_images,
    } = w;
    let mut agent = agent;
    // A `/cd` swaps both for the new folder's.
    let (mut policy, mut facts) = (policy, facts);
    model_images.publish(&agent);
    // The session's first task: the turn-end checkpoint judges against it.
    let mut first_task: Option<String> = None;
    let mut rebuild = rebuild;
    // `/auto` survives a rebuild (`/mode`, `/resume`).
    let mut auto_set: Option<bool> = None;
    while let Some(cmd) = cmds.recv().await {
        if let Some(on) = auto_set {
            agent.gate().set_auto_approve(on);
        }
        // The behaviour rules read whether a goal or queue run is going,
        // and write what a turn found (every rebuilt agent takes it too).
        agent.set_goal_board(rebuild.goal.clone());
        match cmd {
            Cmd::Auto(on) => {
                auto_set = Some(on);
                // Recorded in the audit (a `Flag` row) when it changes.
                agent.gate().set_auto_approve(on);
                let _ = tx.send(PaneEvent::AutoApprove(on));
                let _ = tx.send(PaneEvent::Info(if on {
                    "auto-approve on · rule asks are answered allow · the safety floor still asks · /manual turns it off".to_string()
                } else {
                    "auto-approve off · asks wait for your answer · /auto on turns it back on".to_string()
                }));
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Turn(text, token) => match agent.run_turn(&text, token.clone()).await {
                // An interrupted turn's one line is the loop's own note
                // (the pane shows it as `interrupted`).
                Ok(report) => {
                    let task = first_task.get_or_insert_with(|| text.clone()).clone();
                    let ctx = agent.decide_context();
                    if let Ok(mut c) = decide_ctx.lock() {
                        *c = ctx.clone();
                    }
                    // The checkpoint never holds the turn up: the turn ends
                    // now and the checkpoint runs beside the next one. The
                    // harness waits for it (`Waiting` .. `Idle`) before it
                    // leaves, so an unattended run's receipt has it.
                    let gate = agent.gate_handle();
                    // Review on: a `goal_done` claim on a goal with no
                    // check is put to the decision model even with the
                    // checkpoint off.
                    let review = gate.decision_routing().review_model().is_some()
                        && rebuild
                            .goal
                            .lock()
                            .is_ok_and(|b| b.offered && b.done.is_some());
                    if report.stop != govrun_agent::StopCause::Interrupted
                        && (review || gate.decision_routing().checkpoint_model().is_some())
                    {
                        let _ = tx.send(PaneEvent::Waiting);
                        let (t, cancel) = (tx.clone(), token.clone());
                        let turn_text = text.clone();
                        tokio::spawn(async move {
                            checkpoint(gate, &task, &turn_text, &ctx, &t, &cancel, review).await;
                            let _ = t.send(PaneEvent::Idle);
                        });
                    }
                    let _ = tx.send(PaneEvent::TurnDone {
                        stop: report.stop.word().to_string(),
                        totals: totals(&agent, &facts, &summary_cost),
                    });
                }
                Err(e) => {
                    let _ = tx.send(PaneEvent::Fatal(e.to_string()));
                }
            },
            Cmd::GoalCheck(command, token) => {
                let files_changed = !agent.decide_context().turn_files.is_empty();
                let check = match command {
                    Some(c) => Some(agent.run_goal_check(&c, &token).await),
                    None => None,
                };
                let _ = tx.send(PaneEvent::GoalProof(Box::new(observer::GoalProof {
                    check,
                    files_changed,
                })));
                let _ = tx.send(PaneEvent::RunDone {
                    totals: totals(&agent, &facts, &summary_cost),
                });
            }
            Cmd::Run(command, token) => {
                agent.run_user_command(&command, token).await;
                if let Ok(mut c) = decide_ctx.lock() {
                    *c = agent.decide_context();
                }
                let _ = tx.send(PaneEvent::RunDone {
                    totals: totals(&agent, &facts, &summary_cost),
                });
            }
            Cmd::Compact => {
                // The plan as a card: what is kept, what is folded, the
                // tokens before and after, the receipt last.
                let plan = agent.compact_plan(&govrun_context::CompactOpts::default());
                let before = agent.ledger().request_tokens();
                if agent.compact_now().await {
                    let after = agent.ledger().request_tokens();
                    let receipt = format!(
                        "applied · {} → {}",
                        govrun_core::tokens_k(u64::from(before)),
                        govrun_core::tokens_k(u64::from(after))
                    );
                    let _ = tx.send(PaneEvent::CompactCard(compact_card(&plan, &receipt, false)));
                } else {
                    let _ = tx.send(PaneEvent::Info("nothing to compact yet".to_string()));
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::RefreshPrefix => agent.refresh_prefix(),
            Cmd::Model(id) => {
                let result = match wiring::resolve_model(&id, &policy)
                    .and_then(|i| providers(&i).map(|p| (i, p)))
                {
                    Ok((info, provider)) => {
                        let summarizer = summarizers(provider.clone(), info);
                        agent
                            .switch_model_with(provider, &id, policy.model.window, Some(summarizer))
                            .await
                            .map_err(|e| e.to_string())
                    }
                    Err(e) => Err(e),
                };
                let line = match result {
                    Ok(_) => format!(
                        "model {} · window {}",
                        agent.model().id,
                        window_text(agent.model().context_window)
                    ),
                    Err(e) => format!("model unchanged: {e}"),
                };
                let need = line.contains(wiring::NO_PROVIDER);
                // `model <id> · window N` after a pick is a notice (task
                // 105); `model unchanged: …` stays in the transcript.
                let _ = tx.send(if line.starts_with("model unchanged") {
                    PaneEvent::Info(line)
                } else {
                    PaneEvent::Notice(line)
                });
                if need {
                    let _ = tx.send(PaneEvent::NeedProvider);
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Reprice => {
                let id = agent.model().id.clone();
                if let Ok(info) = wiring::resolve_model(&id, &policy) {
                    agent.reprice(&info);
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::CompactDry => {
                let plan = agent.compact_plan(&govrun_context::CompactOpts::default());
                let lines = if plan.is_empty() {
                    vec![plan.nothing_line()]
                } else {
                    std::iter::once(format!(
                        "dry run · {} → {} tokens · nothing applied",
                        govrun_core::tokens_k(u64::from(plan.before)),
                        govrun_core::tokens_k(u64::from(plan.after))
                    ))
                    .chain(plan.steps.iter().map(|st| format!("· {}", st.label())))
                    .collect()
                };
                for l in lines {
                    let _ = tx.send(PaneEvent::Info(l));
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::CompactKeep(topic) => {
                let opts = govrun_context::CompactOpts {
                    focus: Some(topic),
                    ..Default::default()
                };
                let (plan, result) = agent.compact(opts).await;
                let line = if plan.is_empty() {
                    plan.nothing_line()
                } else {
                    result.receipt()
                };
                let _ = tx.send(PaneEvent::Info(line));
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::AutoCompact(what, save) => {
                let cur = AutoPoint {
                    on: agent.auto_compact_on(),
                    pct: agent.soft_cap(),
                    demote_pct: agent.demote_at_pct(),
                };
                let path = setup::user_config_path();
                let r = compact_auto_reply(&cur, what, save, path.as_deref());
                if let Some(on) = r.set_on {
                    agent.set_auto_compact(on);
                }
                if let Some(p) = r.set_pct {
                    let _ = agent.set_soft_cap(p);
                }
                let _ = tx.send(PaneEvent::Info(r.line));
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Resume(path) => {
                // The session's jobs end with it.
                {
                    let (jobs, gate) = (agent.toolbox().jobs().clone(), agent.gate_handle());
                    let _ = tokio::task::spawn_blocking(move || {
                        stop_jobs(&jobs, Some(&gate), "session end")
                    })
                    .await;
                }
                // The old session's pending `decided:` lines and `@last`
                // text never reach the resumed one.
                notes.clear();
                if let Ok(mut c) = decide_ctx.lock() {
                    *c = Default::default();
                }
                let enforce = agent.gate().mode() == Mode::Enforce;
                let id = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                // The session being left says where it went.
                let _ = agent.session().append(&govrun_agent::SessionLine::Note {
                    turn: agent.turns_run(),
                    text: format!("left for session {} (/resume)", session::short_id(&id)),
                });
                let mut input = rebuild.clone();
                input.model = agent.model().id.clone();
                input.mode = Some(agent.gate().mode());
                input.summary_cost = Some(summary_cost.clone());
                let (dir, at) = (audit_dir.clone(), path.clone());
                let savings = tokio::task::spawn_blocking(move || recorded_savings(&dir, &at))
                    .await
                    .unwrap_or_default();
                let next = match wiring::build(input) {
                    Ok(mut b) => {
                        let team = b.team.clone();
                        for g in agent.toolbox().fence().grants() {
                            b.deps.toolbox.fence().grant(g);
                        }
                        if let Ok(mut slot) = extensions.lock() {
                            *slot = std::mem::take(&mut b.extensions);
                        }
                        // As at start: the flag, else the logged level,
                        // else the policy's.
                        if effort_flag.is_some() {
                            b.cfg.effort = effort_flag;
                        }
                        Agent::resume(b.cfg, b.deps, &path)
                            .await
                            .map(|mut a| {
                                carry_over_resume(&agent, &mut a, savings);
                                if let Some(t) = &team {
                                    t.bind(&mut a);
                                }
                                if effort_flag.is_some() {
                                    a.set_effort(effort_flag);
                                }
                                install_precedent(&mut a, &tx, &rebuild.cancel);
                                a.add_incoming(Arc::new(steer.clone()));
                                a.add_incoming(Arc::new(notes.clone()));
                                a
                            })
                            .map_err(|e| e.to_string())
                    }
                    Err(e) => Err(e),
                };
                match next {
                    Ok(next) => {
                        agent = next;
                        // The month again from the audit: the resumed
                        // session's earlier calls are there already.
                        let mut b = agent.spend_budget();
                        let (dir, spent) = (audit_dir.clone(), agent.budget_spent());
                        b = tokio::task::spawn_blocking(move || {
                            rebase_month(&mut b, Some(&dir), spent);
                            b
                        })
                        .await
                        .unwrap_or(b);
                        agent.set_spend_budget(b);
                        if let Ok(mut a) = asks.lock() {
                            *a = agent.ask_handle();
                        }
                        if let Ok(mut g) = gate.lock() {
                            *g = agent.gate_handle();
                        }
                        let _ = tx.send(PaneEvent::Mode(enforce));
                        let _ = tx.send(PaneEvent::Session(id.clone()));
                        let (at, turns) = (path.clone(), agent.turns_run() as usize);
                        if let Ok(Some(e)) =
                            tokio::task::spawn_blocking(move || session::replay_from(&at, turns))
                                .await
                        {
                            let _ = tx.send(e);
                        }
                        let _ = tx.send(PaneEvent::NextTurn(agent.ledger().current_turn() + 1));
                        let _ = tx.send(PaneEvent::Notice(format!(
                            "resumed {} · {} · the next message continues it",
                            session::short_id(&id),
                            pane::plural(agent.turns_run(), "turn", "turns")
                        )));
                    }
                    Err(e) => {
                        let _ = tx.send(PaneEvent::Info(format!("resume failed: {e}")));
                    }
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::ClearNote(key) => {
                let line = match agent.clear_note(&key).await {
                    Ok(()) => format!("notes: cleared {}", govrun_tui::sanitize(&key)),
                    Err(e) => format!("notes: {e}"),
                };
                let _ = tx.send(PaneEvent::Info(line));
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::LearnDeep => {
                let lines = learn_deep(&agent, &summary_cost).await;
                for l in lines {
                    let _ = tx.send(PaneEvent::Info(l));
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Permissions(None) => {
                let names = agent.toolbox().names();
                let g = agent.gate();
                for l in perms::list_lines(g.policy(), g.session_permissions(), &names, g.mode()) {
                    let _ = tx.send(PaneEvent::Info(l));
                }
                for (row, key) in perms::shape_lines(g.session_permissions()) {
                    let _ = tx.send(PaneEvent::Info(row));
                    let _ = tx.send(PaneEvent::Muted(key));
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Permissions(Some((key, arg))) => {
                let names = agent.toolbox().names();
                if let Ok(Some((class, scope))) = govrun_govern::parse_grant_key(&key) {
                    // A shell shape: kept apart from the tool settings.
                    let on = arg == slash::PermArg::Allow;
                    let line = match scope {
                        None => {
                            agent.gate().set_shape_grants(
                                &[class],
                                on,
                                &format!("/permissions {key}"),
                            );
                            perms::shape_set_line(&agent.gate().rules(), class, on)
                        }
                        Some(scope) => {
                            let changed = agent.gate().set_scoped_grants(
                                &[(class, scope.clone())],
                                on,
                                &format!("/permissions {key}"),
                            );
                            let wide = agent.gate().session_permissions().shape_granted(class);
                            perms::scoped_set_line(
                                &agent.gate().rules(),
                                class,
                                &scope,
                                on,
                                changed,
                                wide,
                            )
                        }
                    };
                    let _ = tx.send(PaneEvent::Info(line));
                } else if !perms::tool_keys(&names).contains(&key) {
                    let _ = tx.send(PaneEvent::Info(perms::unknown_line(&key, &names)));
                } else {
                    // The user's word, recorded in the audit (who, tool,
                    // old and new setting).
                    agent
                        .gate()
                        .set_session_permission(&key, perms::setting(arg));
                    // An ask or a deny takes effect only when enforced.
                    let mut enforced_now = false;
                    if perms::needs_enforce(arg, agent.gate().mode()) {
                        match switch_mode(&agent, &rebuild, &summary_cost, true, &tx, &extensions)
                            .await
                        {
                            Ok(next) => {
                                agent = next;
                                agent.add_incoming(Arc::new(steer.clone()));
                                agent.add_incoming(Arc::new(notes.clone()));
                                if let Ok(mut a) = asks.lock() {
                                    *a = agent.ask_handle();
                                }
                                if let Ok(mut g) = gate.lock() {
                                    *g = agent.gate_handle();
                                }
                                let _ = tx.send(PaneEvent::Mode(true));
                                enforced_now = true;
                            }
                            Err(e) => {
                                let _ = tx.send(PaneEvent::Info(format!(
                                    "enforce could not start ({e}) · {key} {} is recorded, not enforced",
                                    govrun_govern::verdict_word(
                                        perms::setting(arg).unwrap_or(govrun_core::VerdictKind::Ask)
                                    )
                                )));
                            }
                        }
                    }
                    let g = agent.gate();
                    let line = perms::set_line(
                        g.policy(),
                        g.session_permissions(),
                        &key,
                        arg,
                        enforced_now,
                    );
                    let _ = tx.send(PaneEvent::Info(line));
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Mode(enforce) => {
                match switch_mode(&agent, &rebuild, &summary_cost, enforce, &tx, &extensions).await
                {
                    Ok(next) => {
                        agent = next;
                        agent.add_incoming(Arc::new(steer.clone()));
                        agent.add_incoming(Arc::new(notes.clone()));
                        if let Ok(mut a) = asks.lock() {
                            *a = agent.ask_handle();
                        }
                        if let Ok(mut g) = gate.lock() {
                            *g = agent.gate_handle();
                        }
                        let _ = tx.send(PaneEvent::Mode(enforce));
                        let _ = tx.send(PaneEvent::Info(format!(
                            "mode {} for the rest of this session",
                            if enforce { "enforce" } else { "observe" }
                        )));
                    }
                    Err(e) => {
                        let _ = tx.send(PaneEvent::Info(format!("mode unchanged: {e}")));
                    }
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Effort(level) => {
                agent.set_effort(level);
                let line = match (level, agent.effort_status().as_str()) {
                    (None, _) => "effort default (the provider's own) for this session".to_string(),
                    (Some(l), "effort n/a") => format!(
                        "effort {l} · n/a for {} · nothing is sent",
                        agent.model().id
                    ),
                    (Some(l), _) => format!("effort {l} for this session"),
                };
                let _ = tx.send(PaneEvent::Info(line));
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Budget(limit, (old, new)) => {
                let mut b = agent.spend_budget();
                b.session_set = Some(limit);
                agent.set_spend_budget(b);
                let gate = agent.gate_handle();
                let _ = tokio::task::spawn_blocking(move || gate.budget_changed(&old, &new)).await;
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Rewind(plan) => {
                rewind::run(&mut agent, plan, &tx).await;
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Clear(plan) => {
                // The session's jobs end with it.
                {
                    let (jobs, gate) = (agent.toolbox().jobs().clone(), agent.gate_handle());
                    let _ = tokio::task::spawn_blocking(move || {
                        stop_jobs(&jobs, Some(&gate), "session end")
                    })
                    .await;
                }
                // Nothing of the old session's decisions reaches the new one.
                notes.clear();
                if let Ok(mut c) = decide_ctx.lock() {
                    *c = Default::default();
                }
                match clear_session(
                    &agent,
                    &rebuild,
                    &plan,
                    &summary_cost,
                    &audit_dir,
                    &tx,
                    &extensions,
                )
                .await
                {
                    Ok(ClearedAgent { next, team }) => {
                        let old_task = rebuild.task_id;
                        let old_session = agent
                            .session()
                            .path()
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        agent = *next;
                        if let Some(t) = &team {
                            t.bind(&mut agent);
                        }
                        agent.add_incoming(Arc::new(steer.clone()));
                        agent.add_incoming(Arc::new(notes.clone()));
                        rebuild.task_id = plan.new_task;
                        rebuild.permissions = Default::default();
                        if let Ok(mut a) = asks.lock() {
                            *a = agent.ask_handle();
                        }
                        if let Ok(mut g) = gate.lock() {
                            *g = agent.gate_handle();
                        }
                        let session = agent
                            .session()
                            .path()
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| plan.new_task.to_string());
                        let _ = tx.send(PaneEvent::Cleared(Box::new(observer::Cleared {
                            old_task,
                            old_session,
                            new_task: plan.new_task,
                            session,
                            receipt_error: None,
                        })));
                    }
                    Err(e) => {
                        let _ = tx.send(PaneEvent::Info(format!("clear failed: {e}")));
                    }
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Cd(plan) => {
                // The session's jobs end with it.
                {
                    let (jobs, gate) = (agent.toolbox().jobs().clone(), agent.gate_handle());
                    let _ = tokio::task::spawn_blocking(move || {
                        stop_jobs(&jobs, Some(&gate), "session end")
                    })
                    .await;
                }
                // Nothing of the old session's decisions reaches the new one.
                notes.clear();
                if let Ok(mut c) = decide_ctx.lock() {
                    *c = Default::default();
                }
                match cd_session(
                    &agent,
                    &rebuild,
                    &plan,
                    &summary_cost,
                    &audit_dir,
                    &tx,
                    &extensions,
                )
                .await
                {
                    Ok(moved) => {
                        let MovedAgent {
                            next,
                            team,
                            policy: next_policy,
                            facts: next_facts,
                            memory,
                            notes: start_notes,
                        } = moved;
                        let old_task = rebuild.task_id;
                        let old_session = agent
                            .session()
                            .path()
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        agent = *next;
                        if let Some(t) = &team {
                            t.bind(&mut agent);
                        }
                        agent.add_incoming(Arc::new(steer.clone()));
                        agent.add_incoming(Arc::new(notes.clone()));
                        rebuild.task_id = plan.new_task;
                        rebuild.workspace = plan.workspace.clone();
                        rebuild.remember = Some(memory.remember.clone());
                        rebuild.permissions = Default::default();
                        rebuild.team = team
                            .clone()
                            .map_or(wiring::TeamSetup::Off, wiring::TeamSetup::Reuse);
                        policy = next_policy;
                        facts = next_facts.clone();
                        first_task = None;
                        // `--auto` was the old folder's; a `/auto` or
                        // `/manual` given this session holds in the new
                        // folder, else it starts with its own setting.
                        rebuild.auto_approve = false;
                        if let Some(on) = auto_set {
                            agent.gate().set_auto_approve(on);
                        }
                        if let Ok(mut a) = asks.lock() {
                            *a = agent.ask_handle();
                        }
                        if let Ok(mut g) = gate.lock() {
                            *g = agent.gate_handle();
                        }
                        if let Ok(mut v) = plan.views.lock() {
                            *v = Some(cd::CdViews {
                                facts: next_facts,
                                memory,
                                team,
                            });
                        }
                        let session = agent
                            .session()
                            .path()
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| plan.new_task.to_string());
                        let _ = tx.send(PaneEvent::Moved(Box::new(observer::Moved {
                            cleared: observer::Cleared {
                                old_task,
                                old_session,
                                new_task: plan.new_task,
                                session,
                                receipt_error: None,
                            },
                            workspace: plan.workspace.clone(),
                        })));
                        let _ = tx.send(PaneEvent::Mode(agent.gate().mode() == Mode::Enforce));
                        let _ = tx.send(PaneEvent::AutoApprove(agent.gate().auto_approve()));
                        for (kind, line) in start_notes {
                            let _ = tx.send(PaneEvent::Note(kind, line));
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(PaneEvent::Info(format!(
                            "cd failed: {} · the session stays in {}",
                            govrun_tui::sanitize(&e),
                            agent.workspace().display()
                        )));
                    }
                }
                let _ = tx.send(PaneEvent::Totals(totals(&agent, &facts, &summary_cost)));
            }
            Cmd::Images(images) => agent.stage_images(images),
            Cmd::Quit => break,
        }
        // A model switch, a rebuild or a resume may change it.
        model_images.publish(&agent);
    }
    agent
}

/// `/mode`: notes the switch in the session log, then rebuilds the agent
/// on the same session with the gate in the new mode (the gate's mode is
/// fixed for its life, so the session resumes under a new one).
async fn switch_mode(
    agent: &Agent,
    rebuild: &wiring::BuildInput,
    summary_cost: &Arc<AtomicU64>,
    enforce: bool,
    tx: &observer::EventTx,
    extensions: &ExtSlot,
) -> Result<Agent, String> {
    let path = agent.session().path().to_path_buf();
    let note = govrun_agent::SessionLine::Note {
        turn: agent.turns_run(),
        text: format!(
            "mode switched to {} by the user (/mode)",
            if enforce { "enforce" } else { "observe" }
        ),
    };
    agent.session().append(&note).map_err(|e| e.to_string())?;
    let mut input = rebuild.clone();
    input.model = agent.model().id.clone();
    input.mode = Some(if enforce {
        Mode::Enforce
    } else {
        Mode::Observe
    });
    input.summary_cost = Some(summary_cost.clone());
    let mut built = wiring::build(input)?;
    // The session's read and site grants survive the rebuild.
    for g in agent.toolbox().fence().grants() {
        built.deps.toolbox.fence().grant(g);
    }
    for h in agent.toolbox().fence().web().hosts() {
        built.deps.toolbox.fence().web().grant(&h);
    }
    if let Ok(mut slot) = extensions.lock() {
        *slot = std::mem::take(&mut built.extensions);
    }
    let team = built.team.clone();
    let effort = agent.effort();
    let old = agent;
    // The live session, rebuilt while `old` still holds its log: the one
    // place a second agent of this process shares the hold.
    let mut agent = Agent::resume_rebuild(built.cfg, built.deps, &path)
        .await
        .map_err(|e| e.to_string())?;
    carry_over(old, &mut agent);
    if let Some(t) = &team {
        t.bind(&mut agent);
    }
    // The session's level (`--effort`, `/effort`, even `off`) survives
    // the rebuild, and so does the precedent hook.
    agent.set_effort(effort);
    install_precedent(&mut agent, tx, &rebuild.cancel);
    Ok(agent)
}

/// The fresh agent `/clear` built, and the team it binds to.
struct ClearedAgent {
    next: Box<Agent>,
    team: Option<govrun_team::Team>,
}

/// `/clear`: builds the new session (same model, mode, policy, effort and
/// workspace; no session permissions, a new ledger, new checkpoints),
/// then closes the old one as `cleared` (its precedent indexed) and
/// records the new one's start and the guidance it loaded. A failure
/// before the old session is closed leaves it exactly as it was.
async fn clear_session(
    agent: &Agent,
    rebuild: &wiring::BuildInput,
    plan: &ClearPlan,
    summary_cost: &Arc<AtomicU64>,
    audit_dir: &Path,
    tx: &observer::EventTx,
    extensions: &ExtSlot,
) -> Result<ClearedAgent, String> {
    let mut input = rebuild.clone();
    input.task_id = plan.new_task;
    input.model = agent.model().id.clone();
    input.mode = Some(agent.gate().mode());
    // The session's own grants and `s` approvals end with it.
    input.permissions = Default::default();
    input.summary_cost = Some(summary_cost.clone());
    let mut built = wiring::build(input)?;
    let team = built.team.clone();
    let model_id = built.model.id.clone();
    let guides = std::mem::take(&mut built.guides);
    let fresh_extensions = std::mem::take(&mut built.extensions);
    let mut next = Agent::from_deps(built.cfg, built.deps).map_err(|e| e.to_string())?;
    // `/undo`, `/hooks` and `/mcp` now read the new session's.
    if let Ok(mut slot) = extensions.lock() {
        *slot = fresh_extensions;
    }
    next.set_effort(agent.effort());
    next.set_outside_spend(outside_spend(summary_cost.clone(), team.clone()));
    // The limits are the user's and the policy's; the old session's own
    // `/budget` and spend end with it, the month reads its audit file.
    let mut budget = agent.spend_budget();
    budget.session_set = None;
    budget.carried = 0;
    let (dir, mut b) = (audit_dir.to_path_buf(), budget);
    let b = tokio::task::spawn_blocking(move || {
        rebase_month(&mut b, Some(&dir), 0);
        b
    })
    .await
    .map_err(|e| e.to_string())?;
    next.set_spend_budget(b);
    // A new session: the same `[images]`, its own count.
    next.set_image_config(agent.image_config());
    install_precedent(&mut next, tx, &rebuild.cancel);

    // The old session ends: audit `cleared`, then the precedent index.
    let old_task = rebuild.task_id;
    let cost = agent.session_cost() + summary_cost.load(Ordering::Relaxed);
    agent.gate().task_finished(
        FinishReason::Cleared,
        govrun_agent::usd_from_micros(cost),
        plan.files,
        plan.flags,
    );
    let events = LocalAudit::existing(audit_dir)
        .read_task(old_task)
        .unwrap_or_default();
    if let Err(why) = index_precedent(agent.workspace(), agent.session(), &events) {
        let _ = tx.send(PaneEvent::Muted(format!("precedent · not indexed: {why}")));
    }
    // The session socket moves to the new id before the new task is
    // recorded: whatever reads that record and connects (`/launcher`,
    // `govrun attach`, a launcher tile following the clear) finds it.
    if let Some(sc) = &plan.screens
        && let Err(e) = sc.rebind(plan.new_task)
    {
        let _ = tx.send(PaneEvent::Muted(rebind_failed_line(old_task, &e)));
    }
    // The new one begins: its counters start at zero.
    summary_cost.store(0, Ordering::Relaxed);
    let session_id = next.session().path().file_stem().map_or_else(
        || plan.new_task.to_string(),
        |s| s.to_string_lossy().to_string(),
    );
    next.gate().task_started_continuing(
        &model_id,
        &agent.workspace().display().to_string(),
        std::process::id(),
        Some(plan.name.clone()),
        Some(session_id),
        Some(old_task),
    );
    for (source, tokens) in &guides {
        next.gate().guide_applied(source, *tokens);
    }
    Ok(ClearedAgent {
        next: Box::new(next),
        team,
    })
}

/// The fresh agent `/cd` built in the new folder, and what the loop and
/// the harness read from that folder from now on.
struct MovedAgent {
    next: Box<Agent>,
    team: Option<govrun_team::Team>,
    policy: govrun_govern::Policy,
    facts: wiring::FactsView,
    memory: wiring::MemoryView,
    /// The new session's start rows: guides, policy warnings, proposals.
    notes: Vec<(govrun_agent::NoteKind, String)>,
}

/// `/cd`: builds the new session in `plan.workspace` (that folder's
/// policy, brief, memory, checkpoints, hooks, MCP approvals and
/// proposals; the same model, effort, decision model and app link; the
/// mode carried, tightened by the folder's policy; no session
/// permissions, no read or site grants, a new ledger), then ends the old
/// one as a normal end (a note in its log, audit `completed`, its
/// precedent indexed in the old folder) and records the new one's start
/// naming the new folder. A failure before the old session is closed
/// leaves it exactly as it was.
async fn cd_session(
    agent: &Agent,
    rebuild: &wiring::BuildInput,
    plan: &CdPlan,
    summary_cost: &Arc<AtomicU64>,
    audit_dir: &Path,
    tx: &observer::EventTx,
    extensions: &ExtSlot,
) -> Result<MovedAgent, String> {
    let mut input = rebuild.clone();
    input.workspace = plan.workspace.clone();
    input.task_id = plan.new_task;
    // The new folder's memory: its own `remember`.
    input.remember = None;
    input.model = agent.model().id.clone();
    // The mode carries over; the new folder's policy may still enforce.
    input.enforce = agent.gate().mode() == Mode::Enforce;
    input.mode = None;
    // The session's own settings and `s` approvals end with it, and so
    // does `--auto` / `/auto`.
    input.permissions = Default::default();
    input.auto_approve = false;
    input.summary_cost = Some(summary_cost.clone());
    // The team, when there is one, is the new folder's (its `[team]`).
    input.team = match rebuild.team {
        wiring::TeamSetup::Off => wiring::TeamSetup::Off,
        _ => wiring::TeamSetup::New,
    };
    let mut built = wiring::build(input)?;
    // The fence resolved the folder again: it must be the one the user
    // confirmed, or nothing moves (a link swapped in meanwhile).
    if built.deps.toolbox.fence().workspace() != plan.workspace.as_path() {
        return Err(format!(
            "{} changed since the question · nothing moved",
            plan.workspace.display()
        ));
    }
    // Nested instruction files are looked up from the new folder.
    built.cfg.instructions_cwd = Some(plan.workspace.clone());
    let team = built.team.clone();
    let model_id = built.model.id.clone();
    let guides = std::mem::take(&mut built.guides);
    let warnings = std::mem::take(&mut built.policy_warnings);
    let fresh_extensions = std::mem::take(&mut built.extensions);
    let policy = built.policy.clone();
    let (facts, memory) = (built.facts.clone(), built.memory.clone());
    let mut next = Agent::from_deps(built.cfg, built.deps).map_err(|e| e.to_string())?;
    // `/undo`, `/hooks`, `/mcp`, `/roots` and the place row now read the
    // new session's.
    if let Ok(mut slot) = extensions.lock() {
        *slot = fresh_extensions;
    }
    next.set_effort(agent.effort());
    next.set_outside_spend(outside_spend(summary_cost.clone(), team.clone()));
    // The limits are the user's and the policy's; the old session's own
    // `/budget` and spend end with it, the month reads its audit file.
    let mut budget = agent.spend_budget();
    budget.session_set = None;
    budget.carried = 0;
    let (dir, mut b) = (audit_dir.to_path_buf(), budget);
    let b = tokio::task::spawn_blocking(move || {
        rebase_month(&mut b, Some(&dir), 0);
        b
    })
    .await
    .map_err(|e| e.to_string())?;
    next.set_spend_budget(b);
    next.set_image_config(agent.image_config());
    install_precedent(&mut next, tx, &rebuild.cancel);

    // The new session's start rows, as at a start.
    let mut notes: Vec<(govrun_agent::NoteKind, String)> = Vec::new();
    for (source, tokens) in &guides {
        notes.push((
            govrun_agent::NoteKind::Guide,
            format!("{source} · {tokens} tokens"),
        ));
    }
    for w in warnings {
        notes.push((govrun_agent::NoteKind::Flag, format!("policy: {w}")));
    }
    if let Some(line) = setup::Choice::load(&plan.workspace).proposal_line() {
        notes.push((govrun_agent::NoteKind::Flag, line));
    }
    if let Some(line) = next
        .gate()
        .policy()
        .proposals_line(next.gate().repo_confirmed())
    {
        notes.push((govrun_agent::NoteKind::Flag, line));
    }
    if let Some(store) = next.toolbox().fence().checkpoints()
        && !store.claim()
    {
        notes.push((
            govrun_agent::NoteKind::Flag,
            govrun_tools::checkpoint::HELD_ELSEWHERE.to_string(),
        ));
    }

    // The old session ends: a note in its log, audit `completed`, then
    // the precedent index in its own folder.
    let _ = agent.session().append(&govrun_agent::SessionLine::Note {
        turn: agent.turns_run(),
        text: format!("left for {} (/cd)", plan.workspace.display()),
    });
    let old_task = rebuild.task_id;
    let cost = agent.session_cost() + summary_cost.load(Ordering::Relaxed);
    agent.gate().task_finished(
        FinishReason::Completed,
        govrun_agent::usd_from_micros(cost),
        plan.files,
        plan.flags,
    );
    let events = LocalAudit::existing(audit_dir)
        .read_task(old_task)
        .unwrap_or_default();
    if let Err(why) = index_precedent(agent.workspace(), agent.session(), &events) {
        let _ = tx.send(PaneEvent::Muted(format!("precedent · not indexed: {why}")));
    }
    // The session socket moves to the new id, guarding the new folder;
    // one that cannot is closed, never left guarding the old folder.
    if let Some(sc) = &plan.screens
        && let Err(e) = sc.rebind_in(plan.new_task, &plan.workspace)
    {
        sc.close();
        let _ = tx.send(PaneEvent::Info(format!(
            "screens: the session socket could not move to the new folder ({}) · it is closed, attached screens were let go",
            govrun_tui::sanitize(&e.to_string())
        )));
    }
    summary_cost.store(0, Ordering::Relaxed);
    let session_id = next.session().path().file_stem().map_or_else(
        || plan.new_task.to_string(),
        |s| s.to_string_lossy().to_string(),
    );
    next.gate().task_started_continuing(
        &model_id,
        &plan.workspace.display().to_string(),
        std::process::id(),
        Some(plan.name.clone()),
        Some(session_id),
        Some(old_task),
    );
    for (source, tokens) in &guides {
        next.gate().guide_applied(source, *tokens);
    }
    Ok(MovedAgent {
        next: Box::new(next),
        team,
        policy,
        facts,
        memory,
        notes,
    })
}

/// The ask id of `/learn deep`'s confirmation.
pub const LEARN_DEEP_ASK: &str = "learn-deep";

/// `/learn deep`, confirmed: the offline report over the last 30 days,
/// then [`govrun_learn::learn_deep`] with the session's model and
/// provider, which records its `ModelCall` and `GuideApplied` through the
/// gate (a failed call too). Its cost joins the spend.
async fn learn_deep(agent: &Agent, summary_cost: &AtomicU64) -> Vec<String> {
    let ws = agent.workspace().to_path_buf();
    let report = tokio::task::spawn_blocking(move || {
        let since = Some(chrono::Duration::days(30));
        govrun_learn::Inputs::load(&ws, since, chrono::Utc::now())
            .map(|i| govrun_learn::Learner::analyse(&i))
            .map_err(|e| format!("learn deep: {e}"))
    })
    .await
    .unwrap_or_else(|e| Err(format!("learn deep: {e}")));
    let report = match report {
        Ok(r) => r,
        Err(e) => return vec![e],
    };
    match govrun_learn::learn_deep(agent, &report).await {
        Ok(d) => {
            summary_cost.fetch_add(d.cost.total(), Ordering::Relaxed);
            let mut lines = vec![format!(
                "learn deep · {} · {}",
                govrun_learn::DEEP_PATH,
                govrun_core::money::usd_text(d.cost.total())
            )];
            lines.extend(d.summary.lines().map(govrun_tui::sanitize));
            lines
        }
        // A failed summary's spend still joins the total.
        Err(e) => vec![e.charge(summary_cost)],
    }
}

/// How long the precedent recall may hold up a task's first call.
pub const RECALL_TIMEOUT: Duration = Duration::from_secs(3);

/// Indexes one finished session into the workspace's precedent index
/// when `[precedent]` is on: the entry appended, `None` when off or the
/// session has no user message, or why it could not be indexed (the
/// log unreadable, the index unwritable or busy past its one-second wait).
pub fn index_precedent(
    workspace: &std::path::Path,
    session: &govrun_agent::SessionLog,
    events: &[Event],
) -> Result<Option<govrun_precedent::Entry>, String> {
    if !PrecedentCfg::load(workspace).enabled {
        return Ok(None);
    }
    let lines = session
        .lines()
        .map_err(|e| format!("reading the session: {e}"))?;
    let id = session
        .path()
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session")
        .to_string();
    let Some(entry) = govrun_precedent::Precedent::index_session(workspace, &id, &lines, events)
    else {
        return Ok(None);
    };
    govrun_precedent::Index::append(workspace, &entry)
        .map_err(|e| govrun_tui::sanitize(&e.to_string()))?;
    Ok(Some(entry))
}

/// Installs the precedent hook on `agent` when `[precedent]` is on: at
/// start and on every rebuild (`/mode`, `/resume`), so a switch before
/// the first turn keeps it.
fn install_precedent(
    agent: &mut Agent,
    tx: &observer::EventTx,
    cancel: &Arc<Mutex<CancellationToken>>,
) {
    let cfg = PrecedentCfg::load(agent.workspace());
    if cfg.enabled {
        let savings = agent.savings_handle();
        agent.on_task_start(precedent_hook(tx.clone(), cfg, cancel.clone(), savings));
    }
    install_lessons(agent, cancel);
}

/// How long distilling the lessons may hold up a task's first call.
pub const LESSONS_TIMEOUT: Duration = Duration::from_secs(2);

/// Installs the lessons hook on `agent` when lessons are on (`[lessons]
/// enabled`, no `--no-lessons`, no `GOVRUN_NO_LESSONS`). Off means no
/// read, no block, no event.
fn install_lessons(agent: &mut Agent, cancel: &Arc<Mutex<CancellationToken>>) {
    let cfg = LessonsCfg::load(agent.workspace());
    let env = |k: &str| std::env::var(k).ok();
    if lessons_on(&cfg, &env) {
        agent.on_task_start_block(
            govrun_learn::LESSONS_SOURCE,
            lessons_hook(cfg, cancel.clone()),
        );
    }
}

/// Whether lessons run: `[lessons] enabled` and no `GOVRUN_NO_LESSONS`
/// (which `--no-lessons` sets for its run).
pub fn lessons_on(cfg: &LessonsCfg, env: &dyn Fn(&str) -> Option<String>) -> bool {
    lessons_on_with(cfg, env, govrun_core::switches::no_lessons())
}

/// [`lessons_on`] with the `--no-lessons` switch given.
pub fn lessons_on_with(
    cfg: &LessonsCfg,
    env: &dyn Fn(&str) -> Option<String>,
    no_lessons: bool,
) -> bool {
    cfg.enabled && !no_lessons && !govrun_learn::lessons::lessons_off_by_env(env)
}

/// The lessons task-start hook: loads this repo's history (session logs
/// and audit tasks within `[lessons] since_days`), distils it, and
/// returns the capped data block with its note and counts. Nothing when
/// the history holds no lesson, or when the work runs past
/// [`LESSONS_TIMEOUT`] or is cancelled.
pub fn lessons_hook(
    cfg: LessonsCfg,
    cancel: Arc<Mutex<CancellationToken>>,
) -> govrun_agent::StartBlockFn {
    Box::new(move |start: &govrun_agent::TaskStart| {
        let ws = start.workspace.clone();
        let token = cancel.lock().map(|c| c.clone()).unwrap_or_default();
        let since = chrono::Duration::days(cfg.since_days);
        bounded(
            move || lessons_block(&ws, since, chrono::Utc::now()),
            LESSONS_TIMEOUT,
            &token,
        )
        .flatten()
    })
}

/// The lessons block for `ws`: `None` when the history holds none.
pub fn lessons_block(
    ws: &std::path::Path,
    since: chrono::Duration,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<govrun_agent::StartBlock> {
    lessons_block_from(
        ws,
        govrun_learn::lessons::default_audit_dir().as_deref(),
        since,
        now,
    )
}

/// [`lessons_block`] with the audit folder given (`None`: the session
/// logs only), for the benchmark's own history.
pub fn lessons_block_from(
    ws: &std::path::Path,
    audit_dir: Option<&std::path::Path>,
    since: chrono::Duration,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<govrun_agent::StartBlock> {
    let (inputs, audit) = govrun_learn::Lessons::load_from(ws, audit_dir, Some(since), now).ok()?;
    let lessons = govrun_learn::Lessons::distil(&inputs, &audit);
    // Counted from what the block holds: lessons past the token cap are
    // neither sent nor counted.
    let block = govrun_learn::Lessons::block(&lessons)?;
    let (count, sessions) = (block.count(), block.sessions());
    Some(govrun_agent::StartBlock {
        text: block.text,
        note: Some(govrun_learn::Lessons::note(count as usize, sessions)),
        lessons: Some((count, sessions)),
    })
}

/// `[lessons]` in the policy: `enabled` (default true) and `since_days`
/// (default 30, 1 to 365).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LessonsCfg {
    pub enabled: bool,
    pub since_days: i64,
}

impl LessonsCfg {
    pub fn parse(text: &str) -> LessonsCfg {
        let t = text.parse::<toml::Table>().unwrap_or_default();
        let p = t.get("lessons");
        LessonsCfg {
            enabled: p
                .and_then(|p| p.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            since_days: p
                .and_then(|p| p.get("since_days"))
                .and_then(|v| v.as_integer())
                .map_or(govrun_learn::lessons::DEFAULT_SINCE_DAYS, |n| {
                    n.clamp(1, 365)
                }),
        }
    }

    pub fn load(ws: &std::path::Path) -> LessonsCfg {
        LessonsCfg::parse(&std::fs::read_to_string(ws.join(setup::POLICY_FILE)).unwrap_or_default())
    }
}

/// `/cost` with precedent or lessons off: `precedent is off · similar
/// past tasks exist: /precedent shows what they would have saved` when
/// the index has a candidate for `task` (`None`: precedent is on, or no
/// task yet), and `lessons are off · N lessons for this repo · /lessons
/// shows them` when lessons are off (`lessons_since`, in days) and the
/// history holds some. Nothing is estimated here.
pub fn would_have_saved_lines(
    ws: &std::path::Path,
    task: Option<&str>,
    lessons_since: Option<i64>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(task) = task
        && govrun_precedent::Precedent::recall(ws, task, Default::default())
            .is_some_and(|r| !r.entries.is_empty())
    {
        out.push(PRECEDENT_OFF_HINT.to_string());
    }
    if let Some(days) = lessons_since
        && let Ok((inputs, audit)) =
            govrun_learn::Lessons::load(ws, Some(chrono::Duration::days(days)), now)
    {
        let n = govrun_learn::Lessons::distil(&inputs, &audit).len();
        if n > 0 {
            out.push(format!(
                "lessons are off · {} for this repo · /lessons shows them",
                pane::plural(n as u32, "lesson", "lessons")
            ));
        }
    }
    out
}

/// `/cost`'s line when precedent is off and a past task matches.
pub const PRECEDENT_OFF_HINT: &str =
    "precedent is off · similar past tasks exist: /precedent shows what they would have saved";

/// `/precedent` while precedent is off: what a recall for `task` finds,
/// with the recall's own estimate of what it would have saved.
pub fn precedent_off_lines(ws: &std::path::Path, task: &str, max: usize) -> Vec<String> {
    let opts = govrun_precedent::RecallOpts {
        max_entries: max,
        ..Default::default()
    };
    match govrun_precedent::Precedent::recall(ws, task, opts) {
        Some(r) if !r.entries.is_empty() => std::iter::once(format!(
            "precedent is off · {} · ≈ {} would have been saved",
            pane::plural(r.entries.len() as u32, "similar task", "similar tasks"),
            govrun_core::tokens_text(r.saved_estimate_tokens)
        ))
        .chain(r.entries.iter().map(|(e, _)| {
            format!(
                "· {} · {} · {}",
                pane::one_line(&e.task),
                e.finished.format("%Y-%m-%d"),
                e.outcome.word()
            )
        }))
        .collect(),
        _ => vec!["precedent is off · no similar past task".to_string()],
    }
}

/// `/budget <usd>` or `/budget off` done.
pub fn budget_set_line(old: &str, new: &str) -> String {
    format!("budget: session limit {old} → {new} for this session")
}

/// The task-start hook: [`govrun_precedent::Precedent::recall`] with the
/// `[precedent]` settings, given at most [`RECALL_TIMEOUT`] and stopped
/// by Ctrl-C. The rows go to the pane (`/precedent`), the block to the
/// agent's L1.
fn precedent_hook(
    tx: observer::EventTx,
    cfg: PrecedentCfg,
    cancel: Arc<Mutex<CancellationToken>>,
    savings: govrun_core::savings::SharedSavings,
) -> govrun_agent::TaskStartFn {
    precedent_hook_with(
        tx,
        cfg,
        cancel,
        |ws, task, opts| govrun_precedent::Precedent::recall(&ws, &task, opts),
        RECALL_TIMEOUT,
        Some(savings),
    )
}

/// [`precedent_hook`] with the recall and its limit given; a recall that
/// runs past `limit` or is cancelled leaves a muted line in the transcript.
fn precedent_hook_with<R>(
    tx: observer::EventTx,
    cfg: PrecedentCfg,
    cancel: Arc<Mutex<CancellationToken>>,
    recall: R,
    limit: Duration,
    savings: Option<govrun_core::savings::SharedSavings>,
) -> govrun_agent::TaskStartFn
where
    R: Fn(PathBuf, String, govrun_precedent::RecallOpts) -> Option<govrun_precedent::Recall>
        + Clone
        + Send
        + Sync
        + 'static,
{
    Box::new(move |start: &govrun_agent::TaskStart| {
        let opts = govrun_precedent::RecallOpts {
            max_entries: cfg.max_recalled,
            ..Default::default()
        };
        let (ws, task) = (start.workspace.clone(), start.task.clone());
        let token = cancel.lock().map(|c| c.clone()).unwrap_or_default();
        let r = bounded_noted(
            &tx,
            "precedent · recall",
            {
                let recall = recall.clone();
                move || recall(ws, task, opts)
            },
            limit,
            &token,
        )??;
        let rows = r
            .entries
            .iter()
            .map(|(e, _)| pane::PrecedentRow {
                task: e.task.clone(),
                date: e.finished.format("%Y-%m-%d").to_string(),
                outcome: e.outcome.word().to_string(),
                tokens: e.tokens_in + e.tokens_out,
                outline: e
                    .files_read
                    .iter()
                    .map(|f| match &f.outline {
                        Some(o) => format!("{} · {}", f.path, crate::pane::one_line(o)),
                        None => f.path.clone(),
                    })
                    .collect(),
                blocked: e.blocked.clone(),
            })
            .collect();
        let _ = tx.send(PaneEvent::Precedent(rows, r.summary_line()));
        // The recalled outlines stand in for re-reading unchanged files:
        // the recall's own estimate, priced at the model's input price.
        if let Some(l) = &savings
            && let Ok(mut l) = l.lock()
        {
            l.add(
                govrun_core::savings::SavingSource::Precedent,
                r.saved_estimate_tokens,
                None,
            );
        }
        Some(r.block)
    })
}

/// Why [`bounded_why`] gave up on its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skipped {
    /// The limit passed first.
    Timeout,
    /// The cancel token fired (Ctrl-C).
    Cancelled,
    /// The work's thread ended without an answer (it panicked).
    Failed,
}

impl Skipped {
    pub fn word(self) -> &'static str {
        match self {
            Skipped::Timeout => "timeout",
            Skipped::Cancelled => "cancelled",
            Skipped::Failed => "failed",
        }
    }
}

/// [`bounded_why`], and when it gives up a muted `<what> skipped (<why>)`
/// line for the transcript, so a skipped step never goes unsaid.
pub fn bounded_noted<T: Send + 'static>(
    tx: &observer::EventTx,
    what: &str,
    work: impl FnOnce() -> T + Send + 'static,
    limit: Duration,
    cancel: &CancellationToken,
) -> Option<T> {
    match bounded_why(work, limit, cancel) {
        Ok(v) => Some(v),
        Err(why) => {
            let _ = tx.send(PaneEvent::Muted(format!("{what} skipped ({})", why.word())));
            None
        }
    }
}

/// Runs `work` on its own thread and waits for it at most `limit`, or
/// until `cancel` fires: `None` then, and the work's result is dropped
/// when it finishes.
pub fn bounded<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    limit: Duration,
    cancel: &CancellationToken,
) -> Option<T> {
    bounded_why(work, limit, cancel).ok()
}

/// [`bounded`], saying why it gave up.
pub fn bounded_why<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    limit: Duration,
    cancel: &CancellationToken,
) -> Result<T, Skipped> {
    let (done, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    let until = Instant::now() + limit;
    loop {
        if cancel.is_cancelled() {
            return Err(Skipped::Cancelled);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Skipped::Timeout);
        }
        match rx.recv_timeout(left.min(Duration::from_millis(20))) {
            Ok(v) => return Ok(v),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(Skipped::Failed),
        }
    }
}

/// The plan names under `.govrun/plans/`.
pub fn plan_names(ws: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(ws.join(".govrun").join("plans"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let p = e.path();
                    (p.extension().is_some_and(|x| x == "toml"))
                        .then(|| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                        .flatten()
                        .filter(|n| choices::plan_name_ok(n))
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// `[precedent]` in the policy: `enabled` (default true) and
/// `max_recalled` (default 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrecedentCfg {
    pub enabled: bool,
    pub max_recalled: usize,
}

impl PrecedentCfg {
    pub fn parse(text: &str) -> PrecedentCfg {
        let t = text.parse::<toml::Table>().unwrap_or_default();
        let p = t.get("precedent");
        PrecedentCfg {
            enabled: p
                .and_then(|p| p.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            max_recalled: p
                .and_then(|p| p.get("max_recalled"))
                .and_then(|v| v.as_integer())
                .map_or(3, |n| n.clamp(1, 10) as usize),
        }
    }

    pub fn load(ws: &std::path::Path) -> PrecedentCfg {
        PrecedentCfg::parse(
            &std::fs::read_to_string(ws.join(setup::POLICY_FILE)).unwrap_or_default(),
        )
    }
}

/// The compaction card: title, what is kept, each step (what is folded),
/// tokens before and after, the receipt last; `auto ·` for automatic runs.
pub fn compact_card(plan: &govrun_context::CompactPlan, receipt: &str, auto: bool) -> Vec<String> {
    let mut out = vec![format!(
        "{}compaction · {} → {} tokens of {}",
        if auto { "auto · " } else { "" },
        govrun_core::tokens_k(u64::from(plan.before)),
        govrun_core::tokens_k(u64::from(plan.after)),
        govrun_core::tokens_k(u64::from(plan.window))
    )];
    if !plan.keeps.is_empty() {
        out.push(format!("keeps · {}", plan.keeps.join(" · ")));
    }
    out.extend(plan.steps.iter().map(|s| {
        format!(
            "{} · ≈ {}",
            s.label(),
            govrun_core::tokens_k(u64::from(s.saving))
        )
    }));
    out.push(receipt.to_string());
    out.iter().map(|l| crate::pane::shown(l)).collect()
}

/// What forgetting a fact says: the store hides it; its text stays in the
/// journal until compaction.
pub const MEMORY_HIDDEN: &str = "memory: hidden · text stays in the journal until compaction";

/// `200k`, `1M` (see [`govrun_tui::tokens_text`]).
pub fn window_text(tokens: u32) -> String {
    govrun_tui::tokens_text(u64::from(tokens))
}

/// `GOVRUN_HOSTED=1`: the launcher runs this harness in a tile beside its
/// governance column.
pub fn hosted_env(var: &dyn Fn(&str) -> Option<String>) -> bool {
    var("GOVRUN_HOSTED").is_some_and(|v| v.trim() == "1")
}

/// `GOVRUN_HOSTED_HINT=1`: the launcher runs this harness in one of its
/// tiles (beside the column or not).
pub fn hosted_hint_env(var: &dyn Fn(&str) -> Option<String>) -> bool {
    var("GOVRUN_HOSTED_HINT").is_some_and(|v| v.trim() == "1")
}

/// True when an app address is configured: `GOVRUN_APP_URL`, an `[app]`
/// table in the config, or the app's runtime file.
pub fn app_configured() -> bool {
    let config = govrun_core::Config::path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let runtime = govrun_app::runtime_json_path().is_some_and(|p| p.exists());
    app_configured_from(
        std::env::var(govrun_app::APP_URL_ENV).ok().as_deref(),
        &config,
        runtime,
    )
}

/// [`app_configured`] with its inputs passed in.
pub fn app_configured_from(app_url: Option<&str>, config: &str, runtime_file: bool) -> bool {
    let url = app_url.is_some_and(|u| !u.trim().is_empty());
    let table = config
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| {
            t.get("app")
                .and_then(|a| a.as_table())
                .map(|a| !a.is_empty())
        })
        .unwrap_or(false);
    url || table || runtime_file
}

/// Why `/resume` must wait: a running turn, or live team members whose
/// results would land in the wrong conversation.
/// Stops every job of the session still running (exit, cancel, `/cd`,
/// `/resume`, `/clear`), each written to the audit as `job stopped ·
/// <why>`. Blocking: TERM, then KILL after five seconds.
pub fn stop_jobs(
    jobs: &govrun_tools::tools::job::Jobs,
    gate: Option<&govrun_govern::Gate>,
    why: &str,
) -> Vec<govrun_tools::tools::job::JobInfo> {
    let stopped = jobs.stop_all();
    if let Some(g) = gate {
        for j in &stopped {
            g.job_stopped(why, &j.id, &j.command);
        }
    }
    stopped
}

/// True when a running job the turn begun at `turn_began` started or read
/// wrote output since `since`: that output is the turn's activity for the
/// idle limit; other jobs' output is not.
pub fn jobs_active(
    jobs: &govrun_tools::tools::job::Jobs,
    since: std::time::Instant,
    turn_began: std::time::Instant,
) -> bool {
    jobs.active_since(since, turn_began)
}

/// Where a workspace's sessions list their jobs' process groups.
pub fn jobs_ledger_dir(ws: &Path) -> PathBuf {
    ws.join(".govrun").join("jobs")
}

pub fn resume_refusal(turn_running: bool, members_live: usize) -> Option<&'static str> {
    if turn_running {
        Some("a turn is running · resume after it")
    } else if members_live > 0 {
        Some("team members are running · stop them first: /agents")
    } else {
        None
    }
}

impl Harness {
    /// Team members still running.
    fn members_live(&self) -> usize {
        self.team.as_ref().map_or(0, |t| t.running())
    }

    /// Moves every event the loop has sent into the pane.
    pub fn pump(&mut self) -> bool {
        let mut any = false;
        let mut moved = false;
        while let Ok(e) = self.events.try_recv() {
            moved |= matches!(&e.1, PaneEvent::ToolFinished { call, .. } if call.tool == "bash");
            self.take(e);
            any = true;
        }
        any |= self.refresh_place(moved);
        any |= self.follow_llm_for_decision();
        // A refused key stops calls: the header says `unavailable` until
        // a test succeeds or a new pick or key arrives.
        if self.routing.unavailable().is_some() != self.decision_unavailable {
            self.routing_changed();
            any = true;
        }
        any |= self.remote_pump();
        any |= self.poll_idle();
        any |= self.poll_key_run();
        any |= self.poll_attach();
        any |= self.follow_app();
        any |= self.schedule_poll();
        // A lost audit row shows on the status line for the session.
        let missing = self.audit.health().missing();
        if missing != self.pane.audit_missing {
            self.pane.audit_missing = missing;
            any = true;
        }
        self.pane.prune_finished_asks();
        self.pane.prune_remember();
        any
    }

    /// The app came or went: the pane follows (the welcome, the keys card
    /// and the approval hints), with one notice under the status line for
    /// each switch. Cheap: the link's thread does the checking.
    fn follow_app(&mut self) -> bool {
        let mut any = false;
        for ev in self.link.take_events() {
            let line = match ev {
                govrun_app::LinkEvent::Connected => APP_CONNECTED_LINE,
                govrun_app::LinkEvent::Lost => APP_LOST_LINE,
            };
            self.pane.info.connected = ev == govrun_app::LinkEvent::Connected;
            // The audit keeps the switch: after a loss the calls are
            // decided on local rules alone, and the receipt says when.
            if let Some(gate) = self.gate_now() {
                let state = if self.pane.info.connected {
                    "connected"
                } else {
                    "lost"
                };
                gate.record_app_link(state, &self.link.status().address);
            }
            // A notice under the status line, not a transcript line.
            self.pane.apply(PaneEvent::Notice(line.to_string()));
            any = true;
        }
        // Installed or not is a file check: looked at every two seconds
        // while no app answers.
        if !self.pane.info.connected && self.app_checked.elapsed() >= Duration::from_secs(2) {
            self.app_checked = std::time::Instant::now();
            let installed = self.link.state() != govrun_app::AppState::NotInstalled;
            if installed != self.pane.info.app_installed {
                self.pane.info.app_installed = installed;
                any = true;
            }
        }
        any
    }

    /// `/app`: the app card, or with `retry` a look for the app at once.
    fn app_cmd(&mut self, retry: bool) {
        if retry {
            self.app_retry();
        } else {
            let card = appcard::app_list(&self.link.status(), std::time::SystemTime::now());
            self.pane.list = Some(card);
        }
    }

    /// Looks for the app now, on the link's thread; the pane hears of the
    /// result through [`Harness::follow_app`].
    fn app_retry(&mut self) {
        self.link.retry_now();
        self.pane.list = None;
        self.pane.apply(PaneEvent::Info(
            govrun_tui::brand::APP_LOOKING_LINE.to_string(),
        ));
    }

    fn take(&mut self, (at, mut e): observer::Stamped) {
        self.last_activity = std::time::Instant::now();
        // The model's question where no one can answer it (a queue run):
        // refused at once, never shown. Auto-approve does not refuse it.
        if let PaneEvent::Ask(a) = &e
            && govrun_agent::question::is_question(a)
            && let Some(why) = self.cannot_ask()
        {
            let id = a.ask_id.clone();
            if let Ok(h) = self.asks.lock() {
                h.reply_question(
                    &id,
                    govrun_tools::tools::ask_user::Reply::NoOne(why.to_string()),
                );
            }
            return;
        }
        if matches!(e, PaneEvent::Totals(_) | PaneEvent::Idle) {
            self.awaiting = self.awaiting.saturating_sub(1);
        }
        // Work the loop runs beside the turn (the checkpoint): waited for
        // until its `Idle`.
        if matches!(e, PaneEvent::Waiting) {
            self.awaiting += 1;
        }
        // `/clear`: the old session's receipt is written here, from its
        // audit file, before the pane forgets it; the harness then follows
        // the new task.
        // `/clear`, `/cd`: the schedules dropped with the old session.
        let mut dropped = 0;
        if let PaneEvent::Cleared(c) = &mut e {
            // The old session's asks can no longer be answered.
            self.remote.close_all();
            dropped = self.schedule_drop("/clear");
            c.receipt_error = self.save_cleared_receipt(c.old_task, &c.old_session);
            self.task_id = c.new_task;
            self.first_task = None;
            self.rule_shown = None;
            self.undo_pending = None;
            self.add_dir_pending = None;
            self.queue = queue::Queue::default();
            self.goal_forget();
        }
        // `/rewind`: the marks of the turns it went back over go.
        if let PaneEvent::Rewound(r) = &e {
            self.turn_marks.retain(|m| m.turn < r.to_turn);
        }
        // `/cd`: the same, and the harness follows the new folder.
        if let PaneEvent::Moved(m) = &mut e {
            dropped = self.schedule_drop("/cd");
            self.cd_moved(m);
        }
        // What raised a gate ask: `s` and `p` are offered from it, and
        // whether it goes to the phone (`[remote]`; never a floor ask).
        let mut sent_remote = remote::Offer::NotSent;
        if let PaneEvent::Ask(a) = &e
            && let Some(info) = self.gate_now().and_then(|g| g.ask_info(&a.ask_id))
        {
            sent_remote = self.remote.offer(
                &a.ask_id,
                &info,
                &a.tool,
                &a.subject,
                a.reason.as_deref().unwrap_or(&a.summary),
                &self.name,
            );
            self.pane.note_ask_info(&a.ask_id, info);
        }
        let turn_done = match &e {
            PaneEvent::TurnDone { stop, .. } => Some(stop.clone()),
            PaneEvent::RunDone { .. } => Some(String::new()),
            _ => None,
        };
        // A scheduled turn's end (a failed turn ends in `Fatal`).
        let sched_end = match &e {
            PaneEvent::TurnDone { stop, .. } => Some(Some(stop.clone())),
            PaneEvent::Fatal(_) if self.pane.running => Some(None),
            _ => None,
        };
        // The app's Live grid hears each finished turn.
        if matches!(e, PaneEvent::TurnDone { .. })
            && let Some(client) = self.link.client()
        {
            client.turn_end(&self.task_id.to_string());
        }
        // `[notify]`: a turn that ran long enough, or an ask shown for the
        // first time; never in a queue run.
        if !self.unattended {
            match &e {
                PaneEvent::TurnDone { .. } => {
                    if let Some(t) = self.pane.timeline.last() {
                        self.notify
                            .turn_done(at.saturating_duration_since(t.start), at);
                    }
                }
                PaneEvent::Ask(a) if !self.pane.holds_ask(&a.ask_id) => {
                    self.notify.ask_waiting(at);
                }
                _ => {}
            }
        }
        // `/goal`: the proof and the checkpoint's level for the loop; a
        // resumed session brings its own goal.
        let resumed = matches!(e, PaneEvent::Session(_));
        match &e {
            PaneEvent::GoalProof(p) => self.goal_proof_in((**p).clone()),
            PaneEvent::CheckpointLevel(l) => self.goal_level_in(Some(l.clone())),
            PaneEvent::ToolFinished { call, summary, .. } => self.learning_tool(call, summary),
            PaneEvent::TurnDone { .. } => self.learning_turn_ended(),
            _ => {}
        }
        self.pane.apply_at(e, at);
        // Review's counts for the drawer: the agent changes them mid-turn.
        let counts = self.routing.review_counts();
        if self.pane.decision_review_counts != counts {
            self.pane.decision_review_counts = counts;
            self.pane.mark_changed();
        }
        if let Some(stop) = sched_end {
            self.schedule_turn_ended(stop.as_deref());
        }
        if resumed {
            dropped += self.schedule_drop("/resume");
            self.goal_load();
        }
        self.schedule_dropped_line(dropped);
        match sent_remote {
            remote::Offer::Sent => self
                .pane
                .apply(PaneEvent::Muted(remote::SENT_LINE.to_string())),
            remote::Offer::TooLong => self
                .pane
                .apply(PaneEvent::Info(remote::TOO_LONG_LINE.to_string())),
            remote::Offer::NotSent => {}
        }
        // The queue's task ended with its turn (a `!` run is no task),
        // unless the goal's loop goes on with it.
        let task_end = turn_done
            .as_deref()
            .filter(|s| !s.is_empty())
            .filter(|stop| !self.goal_turn_ended(stop))
            .map(|stop| (stop.to_string(), self.queue.current.is_some()));
        if let Some(stop) = task_end.as_ref().map(|(s, _)| s.as_str()) {
            let spent = self.pane.budget_spent();
            let len = self.queue.tasks.len();
            if let Some((n, _)) = self.queue.current
                && let Some(state) = self.queue.finished(stop, spent)
            {
                self.pane.apply(PaneEvent::Info(format!(
                    "queue · task {} of {len} {}",
                    n + 1,
                    state.word()
                )));
                // `no-progress`: three turns with no tool call and no file
                // change stop the queue.
                if self.take_no_progress() {
                    self.queue.running = false;
                    self.pane.apply(PaneEvent::Notice(
                        "queue stopped · no-progress: 3 turns with no tool call and no file change"
                            .to_string(),
                    ));
                }
            }
        }
        // The learning record: the task ends with its turn
        // group (a steered line continues it).
        if let Some((stop, queued)) = task_end
            && self.pane.steer_turn.is_none()
        {
            let word = learning::turn_stop_word(&stop, self.idle_fired);
            self.learning_task_done(word, None, if queued { "queue" } else { "session" });
        }
        // A turn ended with lines still queued: the next turn starts with
        // them now, no keypress.
        if let Some(text) = self.pane.steer_turn.take() {
            self.submit(&text);
        }
        if let Some(command) = self.pane.steer_run.take() {
            self.run(&command);
        }
        if turn_done.as_deref() == Some("") {
            self.goal_after_proof();
        }
        if turn_done.is_some() {
            self.queue_step();
        }
        self.goal_step();
    }

    /// Records a queue change in the audit (`user · session · queue ·
    /// <what>`).
    fn queue_flag(&self, what: &str) {
        if let Some(g) = self.gate_now() {
            g.queue_changed(what);
        }
    }

    /// Adds a task to the queue; its number.
    pub fn queue_add(&mut self, text: &str) -> usize {
        let n = self.queue.add(text);
        self.queue_flag(&queue::added_flag(n));
        n
    }

    /// Adds a task that may carry a goal (`<task> --goal <text> --check
    /// "<command>"`); its number, or why its goal could not be read.
    pub fn queue_add_goal(&mut self, text: &str) -> Result<usize, String> {
        let (task, spec) = goal::split_queue(text)?;
        let n = self.queue.add_with(&task, spec);
        self.queue_flag(&queue::added_flag(n));
        Ok(n)
    }

    /// `/queue start`: runs the waiting tasks, the first now when the
    /// session is idle.
    pub fn queue_start(&mut self) {
        let waiting = self.queue.waiting();
        if waiting == 0 {
            self.pane.apply(PaneEvent::Info(
                "queue: nothing waiting · /queue <task> adds one".into(),
            ));
            return;
        }
        if self.queue.running {
            self.pane.apply(PaneEvent::Info(
                "queue: running already · /queue stop stops it".into(),
            ));
            return;
        }
        self.queue.running = true;
        self.queue.report_due = true;
        self.queue_flag("started");
        self.pane.apply(PaneEvent::Info(format!(
            "queue: started · {waiting} waiting · /queue stop stops after the current task"
        )));
        self.queue_step();
    }

    /// The queue's next move while the session is idle: the next waiting
    /// task as its own turn, or, when the queue ran and nothing more
    /// runs, the receipt with the queue's rows.
    fn queue_step(&mut self) {
        if self.pane.running || self.queue.current.is_some() {
            return;
        }
        if self.queue.running {
            let spent = self.pane.budget_spent();
            let len = self.queue.tasks.len();
            if let Some((i, text)) = self.queue.next(spent) {
                self.pane.apply(PaneEvent::Info(format!(
                    "queue · task {} of {len} · {}",
                    i + 1,
                    queue::clip(&crate::pane::shown(&text), queue::TEXT_COLS)
                )));
                let spec = self.queue.tasks.get(i).and_then(|t| t.goal.clone());
                let text = self.goal_for_task(&text, spec);
                // `no-progress` counts one task's turns, never across tasks.
                if let Ok(mut b) = self.goal_board.lock() {
                    b.fresh_task = true;
                }
                self.submit(&text);
                if self.pane.running {
                    return;
                }
                // The budget kept it from starting: the queue stops.
                self.queue.finished("budget", spent);
            } else {
                self.queue.running = false;
            }
        }
        if self.queue.report_due && self.queue.current.is_none() && !self.queue.running {
            self.queue.report_due = false;
            self.pane
                .apply(PaneEvent::Notice(self.queue.summary_line()));
            self.receipt_with_queue();
        }
    }

    /// `/queue …`.
    fn queue_cmd(&mut self, arg: Option<&str>) {
        let info = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        match queue::parse(arg) {
            Err(e) => info(self, e),
            // An empty queue is one line of status: a notice;
            // the listing of tasks stays in the transcript.
            Ok(queue::Cmd::List) if self.queue.tasks.is_empty() => {
                self.pane.apply(PaneEvent::Notice(queue::EMPTY.to_string()));
            }
            Ok(queue::Cmd::List) => {
                for l in self.queue.lines() {
                    info(self, l);
                }
            }
            Ok(queue::Cmd::Add(text)) => {
                let n = match self.queue_add_goal(&text) {
                    Ok(n) => n,
                    Err(e) => return info(self, e),
                };
                let tail = if self.queue.running {
                    ""
                } else {
                    " · /queue start runs the queue"
                };
                info(self, format!("queue: added task {n}{tail}"));
            }
            Ok(queue::Cmd::Drop(n)) => match self.queue.drop_task(n) {
                Ok(_) => {
                    self.queue_flag(&format!("dropped task {n}"));
                    info(self, format!("queue: dropped task {n}"));
                }
                Err(e) => info(self, e),
            },
            Ok(queue::Cmd::Clear) => {
                let k = self.queue.clear();
                self.queue_flag(&format!("cleared {k}"));
                info(
                    self,
                    format!(
                        "queue: cleared {k} {}",
                        if k == 1 { "task" } else { "tasks" }
                    ),
                );
            }
            Ok(queue::Cmd::Start) => self.queue_start(),
            Ok(queue::Cmd::Stop) => {
                if !self.queue.running {
                    info(self, "queue: not running".to_string());
                } else {
                    self.queue.running = false;
                    self.queue_flag("stopped");
                    info(self, "queue: stops after the current task".to_string());
                    self.queue_step();
                }
            }
        }
    }

    /// Waits up to `timeout` for the next event and applies it with any
    /// that follow. False on timeout.
    pub fn pump_wait(&mut self, timeout: Duration) -> bool {
        match self.events.recv_timeout(timeout) {
            Ok(e) => {
                self.take(e);
                self.pump();
                true
            }
            Err(RecvTimeoutError::Timeout) => {
                let stopped = self.poll_idle();
                self.poll_key_run() | self.poll_attach() | stopped
            }
            Err(RecvTimeoutError::Disconnected) => false,
        }
    }

    /// A `key_command` started for a pick finished: the pick goes on, as
    /// `/model` would (the switch, or the card with why there is no key).
    fn poll_key_run(&mut self) -> bool {
        let access = self.poll_access_run() | self.poll_key_check() | self.poll_prices();
        let done = match &self.key_run {
            Some((_, rx)) => !matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            None => return access,
        };
        if !done {
            return access;
        }
        let Some((id, _)) = self.key_run.take() else {
            return false;
        };
        self.awaiting = self.awaiting.saturating_sub(1);
        if self.pane.running {
            self.pane.apply(PaneEvent::Info(
                "a turn is running · switch after it".to_string(),
            ));
        } else if !self.key_card_for(&id, false) && self.cmds.send(Cmd::Model(id)).is_ok() {
            self.awaiting += 1;
        }
        self.decide_card_due();
        true
    }

    /// Starts the availability check for a Bedrock pick of `id` off the
    /// UI thread ([`access`]); `switch` when the answer may switch to it.
    fn start_access_check(&mut self, id: &str, switch: bool) {
        let check = self
            .access_check
            .clone()
            .unwrap_or_else(|| Arc::new(wiring::bedrock_access));
        let (tx, rx) = std::sync::mpsc::channel();
        let model = id.to_string();
        std::thread::spawn(move || {
            let _ = tx.send(check(&model));
        });
        self.access_run = Some((id.to_string(), switch, rx));
        self.awaiting += 1;
    }

    /// The session's start model: its key is checked with the vendor
    /// once, before the first message goes (a free model list, never a
    /// generation). A rejected key opens the card; no answer lets the
    /// session go on with a notice.
    pub fn check_start_key(&mut self) {
        if let Some(info) = self.key_start.clone() {
            self.key_start_open = self.start_key_check(&info, false);
        }
    }

    /// Starts the key check for `info` off the UI thread when its
    /// provider has one (Anthropic, OpenAI and compatible endpoints with
    /// a key; never local, Bedrock or a key the vendor already took this
    /// session). The provider is built by the session's own factory, so
    /// the check goes where the calls go. True when one started.
    fn start_key_check(&mut self, info: &govrun_provider::ModelInfo, switch: bool) -> bool {
        if !self.full_ui() || self.key_check_run.is_some() {
            return false;
        }
        use govrun_provider::ProviderKind;
        if !matches!(info.api, ProviderKind::Anthropic | ProviderKind::Openai) {
            return false;
        }
        let choice = setup::Choice::load(&self.workspace);
        let Some(var) = keycard::key_var(info, &choice) else {
            return false;
        };
        if self.keys_ok.contains(&key_seen(&var)) {
            return false;
        }
        let Some(factory) = self.key_providers.clone() else {
            return false;
        };
        // A build that fails meets the call's (or the switch's) own line.
        let Ok(provider) = factory(info) else {
            return false;
        };
        if !provider.checks_key() {
            return false;
        }
        let name = govrun_provider::vendor(&info.provider)
            .map(|v| v.name.to_string())
            .unwrap_or_else(|| match info.api {
                ProviderKind::Anthropic => "Anthropic".to_string(),
                _ => "OpenAI".to_string(),
            });
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(wiring::run_key_check(&provider));
        });
        self.pane.apply(PaneEvent::Notice(format!(
            "{KEY_CHECKING} {}",
            govrun_tui::glyph("…", "...")
        )));
        self.key_check_run = Some(KeyCheckRun {
            model: info.id.clone(),
            provider: name,
            var,
            switch,
            rx,
        });
        self.awaiting += 1;
        true
    }

    /// A finished key check: recorded (provider and outcome, never the
    /// key); a key the vendor took lets the pick or the held message go;
    /// a rejected one opens the card; no answer goes on with a notice.
    fn poll_key_check(&mut self) -> bool {
        let answer = match &self.key_check_run {
            Some(r) => match r.rx.try_recv() {
                Ok(a) => a,
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    govrun_provider::KeyCheck::Unknown("the check stopped".to_string())
                }
            },
            None => return false,
        };
        let Some(run) = self.key_check_run.take() else {
            return false;
        };
        self.awaiting = self.awaiting.saturating_sub(1);
        self.pane.withdraw_notice(KEY_CHECKING);
        if let Ok(g) = self.gate.lock() {
            g.key_check(&run.provider, answer.outcome());
        }
        if let govrun_provider::KeyCheck::Rejected { status } = answer {
            let shell = keycard::Shell::detect(&|k: &str| std::env::var(k).ok());
            // At the start, until a key is taken: Esc leaves.
            let quits = self.key_start_open;
            if self.key_held.take().is_some() {
                self.pane.apply(PaneEvent::Info(
                    "not sent: the key was rejected".to_string(),
                ));
            }
            self.pane.open_key_card(keycard::KeyCard::rejected(
                &run.var,
                &run.model,
                &run.provider,
                status,
                quits,
                shell,
            ));
            return true;
        }
        self.key_start_open = false;
        match &answer {
            govrun_provider::KeyCheck::Ok => {
                self.keys_ok.insert(key_seen(&run.var));
            }
            govrun_provider::KeyCheck::Unknown(why) => {
                self.pane.apply(PaneEvent::Notice(format!(
                    "could not check the key: {}, it will be tried on the first call",
                    pane::shown(why)
                )));
            }
            _ => {}
        }
        if run.switch {
            if self.pane.running {
                self.pane.apply(PaneEvent::Info(
                    "a turn is running · switch after it".to_string(),
                ));
            } else if self.cmds.send(Cmd::Model(run.model)).is_ok() {
                self.awaiting += 1;
            }
        }
        if let Some(text) = self.key_held.take() {
            self.submit_plain(&text);
        }
        true
    }

    /// The session starts on a Bedrock model: its availability is checked
    /// once, and a model that is not enabled gets the card (nothing saved).
    pub fn check_start_access(&mut self) {
        let model = self.pane.totals.model.clone();
        if self.full_ui() && self.access_run.is_none() && access::checks(&model) {
            self.start_access_check(&model, false);
        }
    }

    /// A finished availability check: the switch (with a notice when the
    /// check could not be asked), or the card for a model that is not
    /// enabled.
    fn poll_access_run(&mut self) -> bool {
        let answer = match &self.access_run {
            Some((_, _, rx)) => match rx.try_recv() {
                Ok(a) => a,
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    govrun_provider::Access::Unknown("the check stopped".to_string())
                }
            },
            None => return false,
        };
        let Some((id, switch, _)) = self.access_run.take() else {
            return false;
        };
        self.awaiting = self.awaiting.saturating_sub(1);
        let places = self.decision_places();
        let shell = keycard::Shell::detect(&|k: &str| std::env::var(k).ok());
        match access::after(&places, &id, answer, shell, switch) {
            access::Step::Through(notice) => {
                if let Some(n) = notice {
                    self.pane.apply(PaneEvent::Notice(n));
                }
                if switch {
                    if self.pane.running {
                        self.pane.apply(PaneEvent::Info(
                            "a turn is running · switch after it".to_string(),
                        ));
                    } else if self.cmds.send(Cmd::Model(id)).is_ok() {
                        self.awaiting += 1;
                    }
                }
            }
            access::Step::Card(card, saved) => {
                if let Some(Err(e)) = saved {
                    self.pane.apply(PaneEvent::Info(format!("not saved: {e}")));
                }
                self.pane.open_key_card(*card);
            }
        }
        true
    }

    /// Pumps until no turn runs (or one waits for an answer) and every
    /// command sent to the loop is answered.
    pub fn settle(&mut self, limit: Duration) {
        let until = std::time::Instant::now() + limit;
        self.pump();
        while ((self.pane.running && self.pane.ask.is_none()) || self.awaiting > 0)
            && std::time::Instant::now() < until
        {
            self.pump_wait(Duration::from_millis(20));
        }
    }

    /// Starts a turn with `text`. Its cancel token exists from here, so a
    /// Ctrl-C before the loop picks the turn up still cancels it.
    pub fn submit(&mut self, text: &str) {
        // `@image <path>`: attached first (an outside path asks once).
        if self.submit_at_images(text) {
            return;
        }
        self.submit_plain(text);
    }

    /// [`Harness::submit`] once its `@image` words are attached: the
    /// chips go to the agent with the message.
    pub(crate) fn submit_plain(&mut self, text: &str) {
        if self.cd_modal() {
            return;
        }
        // The key is being checked: the message waits for the answer
        // (at most the check's 5 s), never goes on a key not yet known.
        if self.key_check_run.is_some() {
            // One message waits; another is refused, never replaces it.
            if self.key_held.is_some() {
                self.pane
                    .apply(PaneEvent::Notice(KEY_CHECK_BUSY.to_string()));
                return;
            }
            self.key_held = Some(text.to_string());
            self.pane.apply(PaneEvent::Notice(format!(
                "{KEY_CHECKING} {} · the message goes after it",
                govrun_tui::glyph("…", "...")
            )));
            return;
        }
        // A reached budget makes no model call: the row says how to go
        // on (the message stays in the history, ↑ brings it back).
        if let Some(line) = self.pane.budget_reached_line() {
            self.pane.apply(PaneEvent::Info(line));
            return;
        }
        if self.first_task.is_none() {
            self.first_task = Some(text.to_string());
        }
        self.last_activity = std::time::Instant::now();
        self.turn_began = self.last_activity;
        self.idle_fired = false;
        self.goal_turn_starts();
        self.learning_turn_starts(text);
        self.pane.begin_turn(text);
        self.mark_turn(text);
        let token = CancellationToken::new();
        if let Ok(mut c) = self.cancel.lock() {
            *c = token.clone();
        }
        let images = self.take_chips();
        if !images.is_empty() {
            let _ = self.cmds.send(Cmd::Images(images));
        }
        let sent = mention::with_mentions(text, &self.workspace);
        let _ = self.cmds.send(Cmd::Turn(sent, token));
    }

    /// Runs `command` for the user (`!<command>` while idle). Its cancel
    /// token exists from here, so Ctrl-C stops it.
    pub fn run(&mut self, command: &str) {
        if self.cd_modal() {
            return;
        }
        self.pane.begin_run(command);
        let token = CancellationToken::new();
        if let Ok(mut c) = self.cancel.lock() {
            *c = token.clone();
        }
        let _ = self.cmds.send(Cmd::Run(command.to_string(), token));
    }

    /// Answers the pending ask here.
    pub fn answer(&mut self, ask_id: &str, allow: bool) {
        self.last_activity = std::time::Instant::now();
        // Answered here: an answer from the phone is late from now on.
        self.remote.close(ask_id);
        if self.gc_answer(ask_id, allow)
            || self.learn_deep_answer(ask_id, allow)
            || self.undo_answer(ask_id, allow)
            || self.add_dir_answer(ask_id, allow)
            || self.cd_answer(ask_id, allow)
            || self.goal_answer(ask_id, allow)
            // `what is missing?` answered y or n (the phone): skipped.
            || self.goal_missing_reply(ask_id, &govrun_tools::tools::ask_user::Reply::Skipped)
            || self.attach_answer(ask_id, allow)
        {
            return;
        }
        // The agent's own asks, then plan gates and children through the
        // team.
        let answered = self.asks.lock().is_ok_and(|a| a.answer(ask_id, allow))
            || self.team.as_ref().is_some_and(|t| t.answer(ask_id, allow));
        if answered {
            // The APPROVAL INBOX keeps what was answered.
            self.pane.answered(ask_id, allow);
        } else {
            self.pane.drop_ask(ask_id);
        }
        if answered {
            if self.pane.ask.is_none() {
                self.pane.state_word = "running".to_string();
            }
        } else {
            // Its call or member finished first: nothing waits on it now.
            self.pane.apply(PaneEvent::Info("ask expired".to_string()));
        }
    }

    /// Why the model's `ask_user` cannot be answered in this run, when it
    /// cannot: a queue run has no one at the keys. Auto-approve answers
    /// rule asks only; a question to the person is still shown and waits.
    pub(crate) fn cannot_ask(&self) -> Option<&'static str> {
        (self.unattended || self.queue.current.is_some())
            .then_some(govrun_tools::tools::ask_user::NO_ONE)
    }

    /// Answers the model's `ask_user` question shown here: the reply goes
    /// to the waiting tool, and the inbox keeps `asked you · "…" → …`.
    pub fn reply_question(&mut self, ask_id: &str, reply: govrun_tools::tools::ask_user::Reply) {
        use govrun_tools::tools::ask_user::{Reply, SKIPPED_WORD};
        self.last_activity = std::time::Instant::now();
        if self.goal_missing_reply(ask_id, &reply) {
            return;
        }
        let view = self
            .pane
            .ask
            .iter()
            .chain(self.pane.asks_waiting.iter().map(|(_, a)| a))
            .find(|a| a.ask_id == ask_id)
            .cloned();
        let Some(view) = view else {
            return;
        };
        let options = govrun_agent::question::question_options(&view);
        let shown = match &reply {
            Reply::Pick(i) => options.get(*i).cloned().unwrap_or_default(),
            Reply::Text(t) => govrun_core::secrets::redact(t).0,
            _ => SKIPPED_WORD.to_string(),
        };
        let shown: String = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = format!("asked you · \"{}\" → {shown}", view.summary);
        let sent = self
            .asks
            .lock()
            .is_ok_and(|a| a.reply_question(ask_id, reply));
        if sent {
            self.pane.question_answered(ask_id, line);
            if self.pane.ask.is_none() {
                self.pane.state_word = "running".to_string();
            }
        } else {
            self.pane.drop_ask(ask_id);
            self.pane.apply(PaneEvent::Info("ask expired".to_string()));
        }
    }

    /// Denies the pending ask for an unattended run: nobody is here to
    /// answer it. The gate records the reason
    /// ([`govrun_core::UNATTENDED_REASON`]) and the transcript says so.
    pub fn deny_unattended(&mut self, ask_id: &str, subject: &str) {
        self.deny_unattended_because(ask_id, subject, "nobody to answer");
    }

    /// [`Harness::deny_unattended`] with why nobody answered (`no answer
    /// within 600s` after a wait on the phone): the gate records
    /// `unattended: <why>`.
    pub fn deny_unattended_because(&mut self, ask_id: &str, subject: &str, why: &str) {
        self.remote.close(ask_id);
        let reason = format!("unattended: {why}");
        let answered = self
            .asks
            .lock()
            .is_ok_and(|a| a.answer_with(ask_id, false, &reason))
            || self.team.as_ref().is_some_and(|t| t.answer(ask_id, false));
        if answered {
            self.pane.answered(ask_id, false);
            self.pane
                .apply(PaneEvent::Info(unattended_ask_line(subject, why)));
            if self.pane.ask.is_none() {
                self.pane.state_word = "running".to_string();
            }
        } else {
            self.pane.drop_ask(ask_id);
        }
    }

    /// The running agent's gate.
    fn gate_now(&self) -> Option<Arc<govrun_govern::Gate>> {
        self.gate.lock().ok().map(|g| g.clone())
    }

    /// Takes in what the phone sent: an answer to an ask that still waits
    /// answers it once (never a rule); a late one is dropped and audited.
    fn remote_pump(&mut self) -> bool {
        let mut any = false;
        // Peers the session socket refused or evicted, once a minute.
        if let Some(note) = self
            .screens
            .as_ref()
            .and_then(|sc| sc.take_note(std::time::Instant::now()))
            && let Some(g) = self.gate_now()
        {
            g.screens_note(&note);
        }
        if let Some(note) = self.remote.drop_note(std::time::Instant::now())
            && let Some(g) = self.gate_now()
        {
            g.remote_note(&note);
        }
        for (_, why) in self.remote.take_errors() {
            self.pane.apply(PaneEvent::Info(format!(
                "remote · the ask was not sent: {} · answer it here",
                govrun_tui::sanitize(&why)
            )));
            any = true;
        }
        for taken in self.remote.take_answers() {
            any = true;
            let (ask_id, a, late) = match taken {
                remote::Taken::Answer(id, a) => (id, a, false),
                remote::Taken::Late(a) => (String::new(), a, true),
            };
            let word = if a.allow { "allow" } else { "deny" };
            if late || !self.remote.on() || !self.ask_pending(&ask_id) {
                let why = if self.remote.on() {
                    "the ask was already answered"
                } else {
                    "remote is off"
                };
                if let Some(g) = self.gate_now() {
                    g.remote_note(&format!("a late {word} from the phone was dropped · {why}"));
                }
                self.pane.apply(PaneEvent::Info(format!(
                    "remote · a late answer from the phone was dropped: {why}"
                )));
                continue;
            }
            let subject = self
                .pane
                .ask
                .iter()
                .chain(self.pane.asks_waiting.iter().map(|(_, v)| v))
                .find(|v| v.ask_id == ask_id)
                .map(|v| v.subject.clone())
                .unwrap_or_default();
            let answered = self.asks.lock().is_ok_and(|h| {
                h.answer_with(&ask_id, a.allow, govrun_core::remote::REMOTE_NTFY_REASON)
            });
            if answered {
                self.pane.answered(&ask_id, a.allow);
                self.pane
                    .apply(PaneEvent::Info(remote::answered_line(&subject, a.allow)));
                if self.pane.ask.is_none() {
                    self.pane.state_word = "running".to_string();
                }
            }
        }
        any
    }

    /// `/remote`: status, on, off or setup.
    fn remote_cmd(&mut self, arg: slash::RemoteArg) {
        let lines = match arg {
            slash::RemoteArg::Status => {
                remote::status_lines(self.remote.settings(), self.remote.open())
            }
            slash::RemoteArg::Setup => remote::setup_lines(govrun_core::Config::path().as_deref()),
            slash::RemoteArg::On | slash::RemoteArg::Off => {
                let on = arg == slash::RemoteArg::On;
                match self.remote.set_on(on) {
                    Ok(()) => {
                        let word = if on { "on" } else { "off" };
                        if let Some(g) = self.gate_now() {
                            g.remote_note(&format!("user · session · {word}"));
                        }
                        vec![format!(
                            "remote · {word} for this session · your config is unchanged"
                        )]
                    }
                    Err(why) => vec![why],
                }
            }
        };
        for l in lines {
            self.pane.apply(PaneEvent::Info(l));
        }
    }

    /// Asks still waiting on an answer from the phone (`/remote` status).
    pub fn remote_open(&self) -> usize {
        self.remote.open()
    }

    /// True while `ask_id` waits on an answer from the phone.
    pub fn remote_waits_on(&self, ask_id: &str) -> bool {
        self.remote.on() && self.remote.waits_on(ask_id)
    }

    /// The headless wait for an answer from the phone.
    pub fn remote_wait(&self) -> Duration {
        self.remote.wait()
    }

    /// `s` (this session) or `p` (this project, `project`) on an ask:
    /// answers allow and keeps it, or says why it cannot (the ask then
    /// still waits). Only the first screen gets here.
    pub fn remember(&mut self, ask_id: &str, project: bool) {
        let info = self.pane.remember.get(ask_id).cloned();
        let (Some(info), Some(gate)) = (info, self.gate_now()) else {
            self.pane.hint = Some(remember::ONCE_ONLY.to_string());
            return;
        };
        let say = |h: &mut Self, l: String| h.pane.apply(PaneEvent::Info(l));
        if !project {
            match remember::session_plan_for(&info, &gate.ask_targets(ask_id)) {
                Err(why) => self.pane.hint = Some(why),
                Ok(remember::SessionPlan::Grant) => {
                    self.answer(ask_id, true);
                    say(
                        self,
                        "allowed · the grant holds for the rest of this session".into(),
                    );
                }
                Ok(remember::SessionPlan::Folder) => {
                    // A keypress here, never the phone: the call opens its
                    // folder for the session.
                    if let Ok(a) = self.asks.lock() {
                        a.mark_session(ask_id);
                    }
                    self.answer(ask_id, true);
                    say(
                        self,
                        "allowed · the folder stays open for the rest of this session · /roots forget drops it".into(),
                    );
                }
                Ok(remember::SessionPlan::SecretFile) => {
                    // A keypress here, never the phone: the one file stays
                    // readable for the session.
                    match gate.keep_secret_read(ask_id) {
                        Some(file) => {
                            self.answer(ask_id, true);
                            say(
                                self,
                                format!(
                                    "allowed · {} stays readable for the rest of this session",
                                    file.display()
                                ),
                            );
                        }
                        None => self.pane.hint = Some(remember::FLOOR_EVERY_TIME.to_string()),
                    }
                }
                Ok(remember::SessionPlan::Script) => {
                    // A keypress here, never the phone (a floor ask): the
                    // user's answer for that exact run, while it waits.
                    if !self.ask_pending(ask_id) {
                        say(self, remember::ASK_GONE.to_string());
                        return;
                    }
                    match gate.keep_script(ask_id) {
                        Some(file) => {
                            self.answer(ask_id, true);
                            say(self, remember::script_kept_line(&file));
                        }
                        None => self.pane.hint = Some(remember::FLOOR_EVERY_TIME.to_string()),
                    }
                }
                Ok(remember::SessionPlan::Set(key)) => {
                    // The user's word, recorded like `/permissions`.
                    gate.set_session_permission(&key, Some(govrun_core::VerdictKind::Allow));
                    self.answer(ask_id, true);
                    say(
                        self,
                        format!(
                            "allowed · {key} runs without asking for the rest of this session · /permissions {key} reset undoes it"
                        ),
                    );
                }
                Ok(remember::SessionPlan::Shapes(shapes)) => {
                    gate.set_shape_grants(&shapes, true, &info.target);
                    self.answer(ask_id, true);
                    say(self, remember::shapes_granted_line(&shapes));
                }
                Ok(remember::SessionPlan::Once) => {
                    self.answer(ask_id, true);
                    say(self, remember::ONCE_UNSCOPABLE.to_string());
                }
                Ok(remember::SessionPlan::ScopedShapes(grants)) => {
                    gate.set_scoped_grants(&grants, true, &info.target);
                    self.answer(ask_id, true);
                    say(self, remember::scoped_granted_line(&grants));
                }
            }
            return;
        }
        if !self.ask_pending(ask_id) {
            say(self, remember::ASK_GONE.to_string());
            return;
        }
        let edit = match remember::project_plan(&self.workspace, &info, &gate.rules()) {
            Ok(e) => e,
            Err(why) => {
                self.pane.hint = Some(why);
                return;
            }
        };
        // The exact rule, the file and what it covers first; the next key
        // writes it (`y`, Enter) or cancels.
        for l in edit.lines() {
            say(self, l);
        }
        self.pane.confirm_rule = Some(ask_id.to_string());
        self.rule_shown = Some((ask_id.to_string(), edit));
    }

    /// True while `ask_id` still waits for an answer.
    fn ask_pending(&self, ask_id: &str) -> bool {
        let shown = self.pane.ask.as_ref().is_some_and(|a| a.ask_id == ask_id)
            || self
                .pane
                .asks_waiting
                .iter()
                .any(|(_, a)| a.ask_id == ask_id);
        shown
            && self
                .gate_now()
                .is_some_and(|g| g.ask_info(ask_id).is_some())
    }

    /// `y` or Enter after `p` showed its rule: writes it (only while the
    /// ask still waits), adopts it, records it, answers allow.
    pub fn confirm_rule(&mut self, ask_id: &str) {
        let say = |h: &mut Self, l: String| h.pane.apply(PaneEvent::Info(l));
        let edit = match self.rule_shown.take() {
            Some((id, edit)) if id == ask_id => edit,
            _ => {
                self.pane.hint = Some(remember::NOT_WRITTEN.to_string());
                return;
            }
        };
        let Some(gate) = self.gate_now().filter(|_| self.ask_pending(ask_id)) else {
            say(self, remember::ASK_GONE.to_string());
            return;
        };
        if let Err(why) = remember::write_project_rule(&edit) {
            say(self, why);
            return;
        }
        gate.adopt_rules(edit.rules.clone());
        gate.record_project_permission(&edit.key, setup::POLICY_FILE, &edit.place, &edit.rule_line);
        // Every other policy ask's index may have moved: answered once.
        self.pane.remember.retain(|_, i| {
            !matches!(
                i.origin,
                govrun_govern::AskOrigin::Policy(..) | govrun_govern::AskOrigin::BuiltIn(..)
            )
        });
        self.answer(ask_id, true);
        say(
            self,
            format!(
                "added · {} is allowed for this project from the next call · recorded in the audit",
                edit.key
            ),
        );
    }

    /// The idle limit in force: this session's own (`/limit idle`), else the
    /// config's for an unattended run or a queue task, else none.
    fn idle_limit_now(&self) -> Option<Duration> {
        match self.idle_session {
            Some(v) => v,
            None if self.unattended || self.queue.current.is_some() => self.idle_cfg,
            None => None,
        }
    }

    /// Stops the running turn through the cancel path (Ctrl-C's) once it
    /// has shown no activity for the idle limit. Anything in flight is
    /// activity, silent or not: a model call (its own read timeout guards
    /// it), a tool still running, a check, a sub-agent, a wait for a
    /// provider limit. A wait for an ask is idle only when nobody is here
    /// to answer (an unattended run); an interactive session waits for you.
    /// True when it stopped the turn.
    pub fn poll_idle(&mut self) -> bool {
        let Some(limit) = self.idle_limit_now() else {
            return false;
        };
        if !self.pane.running || self.idle_fired {
            return false;
        }
        let waiting_on_you = self.pane.ask.is_some() && !self.unattended;
        if self.pane.in_flight()
            || self.pane.team_running()
            || self.pane.limit_wait.is_some()
            || waiting_on_you
            || jobs_active(&self.jobs, self.last_activity, self.turn_began)
        {
            self.last_activity = std::time::Instant::now();
            return false;
        }
        if self.last_activity.elapsed() < limit {
            return false;
        }
        self.idle_fired = true;
        let why = format!("no activity for {}", govrun_core::limits::span_word(limit));
        let what = match self.queue.current {
            Some((n, _)) => {
                self.queue.idle_stop = Some(why.clone());
                format!("task {} stopped: {why}", n + 1)
            }
            None => format!("turn stopped: {why}"),
        };
        if let Some(g) = self.gate_now() {
            g.idle_stopped(&what);
        }
        self.pane.apply(PaneEvent::Notice(format!(
            "idle limit reached · {why} · /limit idle off"
        )));
        self.cancel();
        true
    }

    /// `/limit`: shows this session's idle limit; `/limit idle <N>m` or
    /// `/limit idle off` sets it for this session only.
    fn limit_cmd(&mut self, limit: Option<Duration>, set: bool) {
        if set {
            self.idle_session = Some(limit);
            self.last_activity = std::time::Instant::now();
        }
        let now = match self.idle_session {
            Some(v) => v,
            None => self.idle_cfg.filter(|_| self.unattended),
        };
        let line = match (set, now) {
            (_, Some(d)) => format!(
                "limit: idle stop after {} with no activity{}",
                govrun_core::limits::span_word(d),
                if set { " · this session only" } else { "" }
            ),
            (true, None) => "limit: idle stop off · this session only".to_string(),
            (false, None) => {
                "limit: no idle stop in this session · /limit idle <N>m sets one".to_string()
            }
        };
        self.pane.apply(PaneEvent::Info(line));
    }

    /// Cancels the running (or just submitted) turn. Its asks end with
    /// it, so none of them waits on the phone any more.
    pub fn cancel(&mut self) {
        if let Ok(c) = self.cancel.lock() {
            c.cancel();
        }
        self.remote.close_all();
        // The session's jobs stop with it, off this thread (TERM, then
        // KILL after five seconds).
        if self.jobs.running() > 0 {
            let (jobs, gate) = (self.jobs.clone(), self.gate_now());
            self.runtime
                .spawn_blocking(move || stop_jobs(&jobs, gate.as_deref(), "session end"));
        }
    }

    /// `/mcp add|remove|enable|disable|test`, off this thread: the user
    /// config is written and the session's servers follow.
    fn mcp_do(&mut self, arg: slash::McpArg) {
        let hub = self.extensions.lock().ok().and_then(|e| e.hub.clone());
        let gate = self.gate_now();
        let ws = self.workspace.clone();
        let Some(config) = self.user_config.clone() else {
            self.pane.apply(PaneEvent::Info(
                "mcp: no config folder could be found".into(),
            ));
            return;
        };
        // `starting <name>…` shows at once, not after the start's wait.
        let tx = self.events_tx.clone();
        self.read_off_thread(move || {
            let policy = govrun_govern::Policy::load(&ws).unwrap_or_default();
            let say = |l: String| {
                tx.send(PaneEvent::Info(l));
            };
            let out = extensions::run_mcp_live(
                &arg,
                hub.as_ref(),
                &policy,
                &ws,
                &config,
                govrun_tui::brand::PRODUCT,
                &say,
            );
            // An approval the user gave here is an audit row.
            if let (slash::McpArg::Approve(name), Some(g)) = (&arg, gate)
                && out
                    .first()
                    .is_some_and(|l| l.starts_with(&format!("mcp server {name} approved")))
            {
                g.record_harness_config(&format!("approved · mcp {name}"));
            }
            out
        });
    }

    /// Runs `read` off this thread; its lines arrive as transcript lines.
    fn read_off_thread(&mut self, read: impl FnOnce() -> Vec<String> + Send + 'static) {
        let tx = self.events_tx.clone();
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            for l in read() {
                let _ = tx.send(PaneEvent::Info(l));
            }
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    /// The session id: the session log's name (the task id until the
    /// pane hears it).
    fn session_id(&self) -> String {
        if self.pane.info.session.is_empty() {
            self.task_id.to_string()
        } else {
            self.pane.info.session.clone()
        }
    }

    /// The budget the receipt names: `(spent, limit)` when a session limit
    /// is set.
    fn receipt_budget(&self) -> Option<(u64, u64)> {
        self.pane
            .totals
            .budget
            .session_limit()
            .map(|l| (self.pane.budget_spent(), l))
    }

    /// `/receipt`: the session's receipt from its records, read off the UI
    /// thread, as one transcript message.
    fn receipt_now(&mut self) {
        self.receipt_rows(Vec::new());
    }

    /// The receipt at the end of a queue run, with the `queue` section.
    fn receipt_with_queue(&mut self) {
        let rows = self.queue.receipt_rows();
        self.receipt_rows(rows);
    }

    /// The receipt of the session `/clear` ended, written to
    /// `.govrun/sessions/<id>.receipt.md` as on quit and not shown; why it
    /// was not written, when it was not.
    fn save_cleared_receipt(&mut self, task: Uuid, session: &str) -> Option<String> {
        self.save_receipt_as(task, session, FinishReason::Cleared)
    }

    /// The receipt of a session that ended in this pane (`/clear`, `/cd`),
    /// written to the workspace's `.govrun/sessions/<id>.receipt.md`.
    fn save_receipt_as(
        &mut self,
        task: Uuid,
        session: &str,
        state: FinishReason,
    ) -> Option<String> {
        let mut r = receipt::load(&receipt::Source {
            workspace: &self.workspace,
            audit: &self.audit,
            task,
            session,
            state: Some(state.as_str()),
            budget: self.receipt_budget(),
        });
        r.set_queue(&self.queue.receipt_rows());
        r.write(&self.workspace).err().map(|e| e.to_string())
    }

    /// The receipt as one transcript message, with these queue rows.
    fn receipt_rows(&mut self, rows: Vec<(usize, String, String, u64)>) {
        let tx = self.events_tx.clone();
        let ws = self.workspace.clone();
        let audit = self.audit.clone();
        let task = self.task_id;
        let session = self.session_id();
        let budget = self.receipt_budget();
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            let mut r = receipt::load(&receipt::Source {
                workspace: &ws,
                audit: &audit,
                task,
                session: &session,
                state: Some(receipt::RUNNING),
                budget,
            });
            r.set_queue(&rows);
            let _ = tx.send(PaneEvent::Receipt(Box::new(r)));
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    /// `/cost`'s lines for savers this session has off, off the UI thread:
    /// said only when there is something they would have used.
    fn would_have_saved(&mut self) {
        let ws = self.workspace.clone();
        let precedent_off = !PrecedentCfg::load(&ws).enabled;
        let lessons = LessonsCfg::load(&ws);
        let env = |k: &str| std::env::var(k).ok();
        let lessons_off = !lessons_on(&lessons, &env);
        if !precedent_off && !lessons_off {
            return;
        }
        let task = self.first_task.clone();
        let since = lessons_off.then_some(lessons.since_days);
        self.read_off_thread(move || {
            would_have_saved_lines(
                &ws,
                task.as_deref().filter(|_| precedent_off),
                since,
                chrono::Utc::now(),
            )
        });
    }

    /// The pane draws full screen (standalone, or hosted in the
    /// launcher's tile): lists and the drawer open there.
    /// Writes what `g` made of the drawer to `[ui] governance` in the
    /// user's config (never the repository's policy), once the `g` stands.
    fn remember_drawer(&mut self) {
        let Some(open) = self.pane.take_drawer_pref(Instant::now()) else {
            return;
        };
        // Set for this run by the host: the saved choice is left alone.
        if drawer_for_this_run().is_some() {
            return;
        }
        if let Some(path) = &self.user_config
            && let Err(why) = remember_governance(path, open)
        {
            self.pane.apply(PaneEvent::Muted(format!(
                "governance · not remembered: {why}"
            )));
        }
    }

    fn full_ui(&self) -> bool {
        self.pane.info.standalone
    }

    /// Marks the session as an unattended run (a queue): `/clear` has
    /// nobody to clear for.
    pub fn set_unattended(&mut self, on: bool) {
        self.unattended = on;
    }

    /// `/clear` (`/reset`): the loop ends this session (receipt, audit
    /// `cleared`) and begins a fresh one in this pane, its session socket
    /// moved to the new id. Refused while a turn runs, unattended, and in a
    /// launcher's child (`--child`: the launcher records its start and
    /// finish, so it ends instead). A grown launcher's tile, or a screen
    /// pulled into one, follows the clear.
    fn clear_cmd(&mut self) {
        let refuse = if self.unattended {
            Some("clear: nobody to clear for")
        } else if !self.standalone && !self.adopted {
            Some("clear: this session is a launcher's child · children end instead")
        } else {
            crate::rewind::busy_line_for(self.pane.running, self.pane.ask_kind(), self.awaiting)
        };
        if let Some(why) = refuse {
            self.pane.apply(PaneEvent::Info(why.to_string()));
            return;
        }
        let events = self.audit.read_task(self.task_id).unwrap_or_default();
        let (files, flags) = counts(&events);
        let plan = ClearPlan {
            new_task: Uuid::new_v4(),
            name: self.name.clone(),
            files,
            flags,
            screens: self.screens.clone(),
        };
        if self.cmds.send(Cmd::Clear(plan)).is_ok() {
            // The loop answers with the hand-over and the new totals.
            self.awaiting += 1;
        }
    }

    /// Runs a slash command. `Some(finish)` when it ends the session.
    pub fn slash(&mut self, input: &str) -> Option<Finish> {
        let info = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        match slash::parse(input) {
            Err(e) => info(self, e),
            Ok(slash::Slash::Hooks) => {
                let ext = self.extensions.clone();
                self.read_off_thread(move || {
                    let e = ext.lock().map(|e| e.clone()).unwrap_or_default();
                    extensions::hooks_lines(&e)
                });
            }
            Ok(slash::Slash::HooksApprove(name)) => {
                let gate = self.gate_now();
                let Some(config) = self.user_config.clone() else {
                    info(self, "hooks: no config folder could be found".into());
                    return None;
                };
                self.read_off_thread(move || {
                    let out = extensions::approve_hook(&name, &config);
                    if out[0].starts_with("hook ")
                        && let Some(g) = gate
                    {
                        g.record_harness_config(&format!("approved · hook {name}"));
                    }
                    out
                });
            }
            Ok(slash::Slash::Mcp) => {
                // A server added in a terminal (or by the agent) since the
                // session started is listed too, not started.
                if let Some(hub) = self.extensions.lock().ok().and_then(|e| e.hub.clone())
                    && let Some(config) = self.user_config.clone()
                {
                    extensions::sync_hub(&hub, &config, &self.workspace);
                }
                // With servers: the card (↑/↓, e on/off, r remove, t test).
                let card = self
                    .extensions
                    .lock()
                    .ok()
                    .and_then(|e| extensions::mcp_card(&e));
                match card {
                    Some(card) => {
                        info(self, extensions::MCP_HELP.to_string());
                        self.pane.open_list(card);
                    }
                    None => {
                        let ext = self.extensions.clone();
                        self.read_off_thread(move || {
                            let e = ext.lock().map(|e| e.clone()).unwrap_or_default();
                            extensions::mcp_lines(&e)
                        });
                    }
                }
            }
            Ok(slash::Slash::McpDo(arg)) => self.mcp_do(arg),
            Ok(slash::Slash::Auto(None)) => {
                let line = if self.pane.auto_approve {
                    "auto-approve on · /manual turns it off"
                } else {
                    "auto-approve off · /auto on answers rule asks allow"
                };
                info(self, line.to_string());
            }
            Ok(slash::Slash::Auto(Some(on))) => {
                if on == self.pane.auto_approve {
                    info(
                        self,
                        format!("auto-approve {} already", if on { "on" } else { "off" }),
                    );
                } else if self.cmds.send(Cmd::Auto(on)).is_ok() {
                    self.awaiting += 1;
                }
            }
            Ok(slash::Slash::Roots(forget)) => self.roots(forget),
            Ok(slash::Slash::Egress(confirm)) => self.egress_cmd(confirm),
            Ok(slash::Slash::Behaviour) => self.behaviour_cmd(),
            Ok(slash::Slash::Undo(k)) => self.undo(k),
            Ok(slash::Slash::Checkpoints) => self.checkpoints(),
            Ok(slash::Slash::Rewind(n)) => self.rewind_cmd(n),
            Ok(slash::Slash::Jobs(arg)) => self.jobs_cmd(arg),
            Ok(slash::Slash::Receipt) => self.receipt_now(),
            Ok(slash::Slash::App(retry)) => self.app_cmd(retry),
            Ok(slash::Slash::Queue(arg)) => self.queue_cmd(arg.as_deref()),
            Ok(slash::Slash::Goal(arg)) => self.goal_cmd(arg.as_deref()),
            Ok(slash::Slash::Schedule(arg)) => self.schedule_cmd(arg.as_deref()),
            Ok(slash::Slash::Limit(d, set)) => self.limit_cmd(d, set),
            Ok(slash::Slash::AddDir(path)) => self.add_dir_ask(&path),
            Ok(slash::Slash::Cd(arg)) => self.cd_cmd(arg),
            Ok(slash::Slash::Remote(arg)) => self.remote_cmd(arg),
            Ok(slash::Slash::Permissions(arg)) => {
                if arg.is_some() && self.pane.running {
                    info(self, "a turn is running · set it after it".to_string());
                } else if self.cmds.send(Cmd::Permissions(arg)).is_ok() {
                    self.awaiting += 1;
                }
            }
            Ok(slash::Slash::Copy(arg)) => self.copy(arg),
            Ok(slash::Slash::History(true)) => {
                self.pane.clear_history();
                self.pane
                    .apply(PaneEvent::Notice("history cleared".to_string()));
            }
            Ok(slash::Slash::History(false)) => {
                self.pane.apply(PaneEvent::Info(
                    "/history clear forgets what you typed before".to_string(),
                ));
            }
            Ok(slash::Slash::Mouse(Some(on))) => self.mouse(on),
            Ok(slash::Slash::Transcript(rows)) => self.transcript(rows),
            Ok(slash::Slash::Notify(on)) => self.notify_slash(on),
            Ok(slash::Slash::Voice(arg)) => self.voice_slash(arg),
            Ok(slash::Slash::Mouse(None)) => {
                let line = if self.pane.mouse_off {
                    "mouse released · the terminal selects text · /mouse on takes it back"
                } else {
                    "mouse captured · drag to select and copy · /mouse off releases it"
                };
                info(self, line.to_string());
            }
            Ok(slash::Slash::Help(arg)) => {
                // The transcript indents info lines two columns.
                let cols = (self.term_size)().map_or(80, |(c, _)| usize::from(c));
                let (first, lines) = slash::help_reply(arg.as_deref(), cols.saturating_sub(6));
                if first {
                    self.pane.apply(PaneEvent::HelpScreen(false));
                } else {
                    for l in lines {
                        info(self, l);
                    }
                }
            }
            Ok(slash::Slash::Quit) => return Some(Finish::Completed),
            Ok(slash::Slash::Screens) => {
                let local = crossterm::terminal::size().ok();
                let (attached, short) = match &self.screens {
                    Some(sc) => (sc.sizes(), Some(sc.short_id())),
                    None => (Vec::new(), None),
                };
                for l in screens::screens_lines(local, &attached, short.as_deref()) {
                    info(self, l);
                }
            }
            Ok(slash::Slash::LauncherOff) => {
                let tile = self.pane.info.tile;
                let (releasing, line) = launcher_off(self.grown.as_deref_mut(), tile);
                self.releasing |= releasing;
                if let Some(line) = line {
                    info(self, line);
                }
            }
            Ok(slash::Slash::LauncherStatus) => {
                let line = launcher_status(self.grown.is_some(), self.pane.info.tile);
                info(self, line.to_string());
            }
            Ok(slash::Slash::Launcher) => {
                if self.pane.info.tile || self.grown.is_some() {
                    info(self, IN_LAUNCHER.to_string());
                } else if !self.pane.info.launcher {
                    // `[launcher] enabled` off (the default): one line.
                    info(self, govrun_core::config::LAUNCHER_OFF_LINE.to_string());
                } else if self.grow.is_some()
                    && (self.term_size)().is_some_and(|(c, r)| grow_fits(c, r))
                {
                    // The terminal loop lets go of the terminal and starts
                    // the launcher on it.
                    self.grow_wanted = true;
                } else {
                    let line = launcher_line(&self.windows, &self.workspace);
                    info(self, line);
                }
            }
            Ok(slash::Slash::Brief) => {
                let ws = self.workspace.clone();
                self.read_off_thread(move || brief_lines(&ws));
            }
            // Read off the UI thread: the journal lock can wait.
            Ok(slash::Slash::Memory) if self.full_ui() => self.refresh_memory(None),
            Ok(slash::Slash::MemoryForget(id)) if self.full_ui() => self.refresh_memory(Some(id)),
            Ok(slash::Slash::MemoryForget(id)) => {
                let memory = self.memory.clone();
                self.read_off_thread(move || {
                    vec![match (memory.forget)(&id) {
                        Ok(true) => MEMORY_HIDDEN.to_string(),
                        Ok(false) => "memory: that fact is already gone".to_string(),
                        Err(e) => format!("memory: {e}"),
                    }]
                });
            }
            Ok(slash::Slash::Memory) => {
                let list = self.memory.list.clone();
                self.read_off_thread(move || {
                    let facts = list();
                    if facts.is_empty() {
                        vec!["memory: nothing remembered yet".to_string()]
                    } else {
                        // The id is what `/memory forget <id>` takes.
                        facts
                            .into_iter()
                            .map(|(id, f)| format!("· {f} · {id}"))
                            .collect()
                    }
                });
            }
            Ok(slash::Slash::Decision(arg)) => self.decision_cmd(arg),
            Ok(slash::Slash::Decide(arg)) => self.decide_cmd(arg),
            Ok(slash::Slash::DecideCard) => self.decide_card_cmd(),
            Ok(slash::Slash::Cost) => {
                let line = cost_spend_line(&self.pane);
                let t = &self.pane.totals;
                let cache = cost_cache_line(&t.cache_status, &t.cache_drawer);
                // The summarizer's spend counts the decision calls beside it:
                // compaction's own cost is the rest.
                let decided: u64 = self.pane.decisions.iter().map(|d| d.cost_micro).sum();
                let (saved, basis) = t
                    .savings
                    .split_cost_lines(t.summarizer_micro_usd.saturating_sub(decided));
                info(self, line);
                // The spend by agent: main, each subagent by name, the
                // summarizer, then the total the status line shows.
                if self.pane.totals.priced {
                    for l in pane::spend_breakdown_lines(&self.pane, None) {
                        info(self, l);
                    }
                    self.pane.apply(PaneEvent::Muted(
                        govrun_tui::brand::SPEND_ESTIMATE_LINE.to_string(),
                    ));
                }
                // The decision calls, inside the spend above.
                if let Some(l) = cost_decisions_line(&self.pane) {
                    info(self, l);
                }
                // Where the prices come from, and a hint once they are old.
                if let Some((config, data, user, offline)) = self.prices_dirs() {
                    let ctx = prices_cli::Ctx {
                        config_dir: &config,
                        data_dir: &data,
                        user_config: &user,
                        offline,
                        tty: false,
                        session: prices_cli::Session::Outside,
                        now: chrono::Utc::now(),
                    };
                    for l in prices_cli::cost_lines(&ctx) {
                        self.pane.apply(PaneEvent::Muted(l));
                    }
                }
                if let Some(c) = cache {
                    info(self, c);
                }
                // What the savers kept off the bill, each with its basis.
                for l in saved {
                    info(self, l);
                }
                self.pane.apply(PaneEvent::Muted(basis.to_string()));
                if !self.pane.totals.savings.is_empty() {
                    self.pane.apply(PaneEvent::Muted(
                        govrun_core::savings::SAVINGS_ESTIMATE_LINE.to_string(),
                    ));
                }
                self.would_have_saved();
            }
            Ok(slash::Slash::Budget(arg)) => {
                let spent = self.pane.budget_spent();
                let mut b = self.pane.totals.budget;
                let change = match arg {
                    None => {
                        for l in b.show_lines(spent) {
                            info(self, l);
                        }
                        None
                    }
                    Some(slash::BudgetArg::Usd(m)) => Some(b.set_session(m)),
                    Some(slash::BudgetArg::Off) => Some(b.set_off()),
                };
                match change {
                    None => {}
                    Some(Err(why)) => info(self, why),
                    Some(Ok((old, new))) => {
                        // At once, so the row and the next message see it.
                        self.pane.totals.budget = b;
                        let limit = b.session_set.flatten();
                        if self
                            .cmds
                            .send(Cmd::Budget(limit, (old.clone(), new.clone())))
                            .is_ok()
                        {
                            self.awaiting += 1;
                        }
                        info(self, budget_set_line(&old, &new));
                    }
                }
            }
            Ok(slash::Slash::Resume) if self.full_ui() => {
                let all = session::list(&self.workspace);
                if let Some(why) = resume_refusal(false, self.members_live()) {
                    info(self, why.to_string());
                } else if all.is_empty() {
                    info(self, "no earlier sessions in this workspace".to_string());
                } else {
                    let current = self.pane.info.session.clone();
                    self.pane.open_list(choices::resume_list(&all, &current));
                }
            }
            Ok(slash::Slash::Resume) => {
                let ws = self.workspace.clone();
                self.read_off_thread(move || {
                    let all = session::list(&ws);
                    if all.is_empty() {
                        return vec!["no earlier sessions in this workspace".to_string()];
                    }
                    std::iter::once(
                        "sessions (resume with govrun harness --resume <id>):".to_string(),
                    )
                    .chain(all.iter().take(10).map(|s| s.line()))
                    .collect()
                });
            }
            Ok(slash::Slash::Compact) if self.full_ui() => {
                let cap = self.pane.totals.soft_cap;
                self.pane.open_list(choices::compact_list(cap));
            }
            Ok(slash::Slash::CompactWith(arg)) => {
                let cmd = match arg {
                    slash::CompactArg::Dry => Cmd::CompactDry,
                    slash::CompactArg::Keep(t) => Cmd::CompactKeep(t),
                    slash::CompactArg::Auto(w, save) => Cmd::AutoCompact(w, save),
                };
                if self.pane.running {
                    info(self, "a turn is running · compact after it".to_string());
                } else if self.cmds.send(cmd).is_ok() {
                    self.pane.compact_asked = true;
                    self.awaiting += 1;
                }
            }
            Ok(slash::Slash::Provider) if self.full_ui() => {
                let choice = setup::Choice::load(&self.workspace);
                // A key pasted for this session counts as set.
                let var = |k: &str| govrun_core::session_keys::env_var(k);
                let env = setup::Env {
                    var: &var,
                    // A short probe: the UI waits for it.
                    ollama: setup::ollama_reachable_within(Duration::from_millis(50)),
                };
                let current = setup::Provider::of_model(&self.pane.totals.model).key();
                let l = choices::provider_list(&env, choice.key_env.as_deref(), Some(current));
                self.pane.open_list(l);
            }
            Ok(slash::Slash::Provider) => {
                info(
                    self,
                    "provider · Anthropic · /model <id> switches the model".to_string(),
                );
            }
            Ok(slash::Slash::Clear) => self.clear_cmd(),
            Ok(slash::Slash::Compact) => {
                if self.pane.running {
                    info(self, "a turn is running · compact after it".to_string());
                } else if self.cmds.send(Cmd::Compact).is_ok() {
                    self.pane.compact_asked = true;
                    self.awaiting += 1;
                }
            }
            Ok(slash::Slash::ModelCost(arg)) => self.model_cost(arg),
            Ok(slash::Slash::Prices(arg)) => self.prices_cmd(arg),
            Ok(slash::Slash::Model(None)) if self.full_ui() => {
                if self.pane.running {
                    info(self, "a turn is running · switch after it".to_string());
                } else {
                    self.pane.open_model_list("");
                }
            }
            Ok(slash::Slash::Model(None)) => {
                let m = self.pane.totals.model.clone();
                info(self, format!("model {m} · /model <id> switches"));
            }
            Ok(slash::Slash::Audit) if self.full_ui() => {
                let events = self.audit.read_task(self.task_id).unwrap_or_default();
                if events.is_empty() {
                    info(self, "audit: no events recorded yet".to_string());
                } else {
                    self.pane.open_list(choices::audit_list(&events, 20));
                }
            }
            Ok(slash::Slash::Audit) => {
                let audit = self.audit.clone();
                let id = self.task_id;
                self.read_off_thread(move || audit_lines(&audit, id, 10));
            }
            Ok(slash::Slash::Gc) => self.gc_start(),
            Ok(slash::Slash::Learn) => self.learn_analyse(),
            Ok(slash::Slash::LearnRecord) => {
                for l in self.learning_lines() {
                    self.pane.apply(PaneEvent::Info(l));
                }
            }
            Ok(slash::Slash::Rate(arg)) => self.learning_rate(arg.as_deref()),
            Ok(slash::Slash::LearnApply(nums)) => self.learn_apply(nums),
            Ok(slash::Slash::LearnDeep) => self.learn_deep_ask(),
            Ok(slash::Slash::Agents) => match &self.team {
                Some(t) if self.full_ui() => {
                    let members = t.members();
                    if members.is_empty() {
                        info(self, "agents: none started yet in this session".to_string());
                    } else {
                        self.pane.open_list(choices::agents_list(&members));
                    }
                }
                Some(t) => {
                    let lines: Vec<String> = t.members().iter().map(|m| m.line()).collect();
                    for l in lines {
                        info(self, l);
                    }
                }
                None => info(
                    self,
                    "agents: the team is off ([team] enabled = false)".to_string(),
                ),
            },
            Ok(slash::Slash::Run(None)) => {
                let names = plan_names(&self.workspace);
                if names.is_empty() {
                    info(self, "run: no plans in .govrun/plans/".to_string());
                } else if self.full_ui() {
                    self.pane.open_list(choices::plans_list(&names));
                } else {
                    info(self, format!("plans: {}", names.join(", ")));
                }
            }
            Ok(slash::Slash::Run(Some((name, goal)))) => self.run_plan(&name, &goal),
            Ok(slash::Slash::Context) => {
                let t = &self.pane.totals;
                // The context in full (tokens, window, the compaction
                // point) and the guides loaded: the status line keeps only
                // the share.
                let mut rows = Vec::new();
                if !self.pane.context_line.trim().is_empty() {
                    rows.push(govrun_tui::sanitize(&self.pane.context_line));
                }
                rows.push(format!("window {}", window_text(self.pane.info.window)));
                for i in &self.pane.items {
                    if let pane::Item::Note(govrun_agent::NoteKind::Guide, g) = i {
                        rows.push(format!("guide · {}", govrun_tui::sanitize(g)));
                    }
                }
                rows.push(if t.strategy_line.is_empty() {
                    "no strategy decisions yet".to_string()
                } else {
                    t.strategy_line.clone()
                });
                rows.extend(t.strategy_last.iter().cloned());
                if self.full_ui() {
                    self.pane.drawer_detail = Some(("Context".to_string(), rows));
                    self.pane.open_drawer();
                } else {
                    for r in rows {
                        info(self, r);
                    }
                }
            }
            Ok(slash::Slash::Lessons) => self.lessons_list(),
            Ok(slash::Slash::Precedent) => {
                let cfg = PrecedentCfg::load(&self.workspace);
                if self.pane.precedent.is_empty()
                    && !cfg.enabled
                    && let Some(task) = self.first_task.clone()
                {
                    // Off: what a recall would have found, read only.
                    let ws = self.workspace.clone();
                    self.read_off_thread(move || precedent_off_lines(&ws, &task, cfg.max_recalled));
                } else if self.pane.precedent.is_empty() {
                    info(self, "precedent: no similar past task recalled".to_string());
                } else {
                    let l = choices::precedent_list(&self.pane.precedent);
                    self.pane.open_list(l);
                }
            }
            Ok(slash::Slash::Notes) => {
                let notes = self.pane.totals.notes.clone();
                if notes.is_empty() {
                    info(self, "notes: none kept this session".to_string());
                } else {
                    self.pane.open_list(choices::notes_list(&notes));
                }
            }
            Ok(slash::Slash::Effort(None)) if self.full_ui() => {
                self.pane.open_effort_list();
            }
            Ok(slash::Slash::Effort(None)) => {
                let t = &self.pane.totals;
                let word = t.effort_status();
                info(
                    self,
                    format!("{word} · /effort low|medium|high|max|off sets it"),
                );
            }
            Ok(slash::Slash::Effort(Some(level))) => {
                // Applies from the next call; a running turn keeps its own.
                self.pane.set_effort(level);
                if self.cmds.send(Cmd::Effort(level)).is_ok() {
                    self.awaiting += 1;
                }
            }
            Ok(slash::Slash::Mode(None)) if self.full_ui() => {
                let l = choices::mode_list(self.pane.info.enforced);
                self.pane.open_list(l);
            }
            Ok(slash::Slash::Mode(None)) => {
                for l in slash::mode_lines(self.pane.info.enforced) {
                    info(self, l);
                }
            }
            Ok(slash::Slash::Mode(Some(enforce))) => {
                if self.pane.running {
                    info(self, "a turn is running · switch after it".to_string());
                } else if enforce == self.pane.info.enforced {
                    info(
                        self,
                        format!(
                            "mode {} already",
                            if enforce { "enforce" } else { "observe" }
                        ),
                    );
                } else if enforce && !self.workspace.join(setup::POLICY_FILE).exists() {
                    info(self, "no .govrun/policy.toml · run govrun init".to_string());
                } else if self.cmds.send(Cmd::Mode(enforce)).is_ok() {
                    self.awaiting += 1;
                }
            }
            Ok(slash::Slash::ModelConfirm) => self.model_confirm(),
            // `/model haiku`: a filter unless it names a model exactly.
            Ok(slash::Slash::Model(Some(id)))
                if self.full_ui()
                    && !self.pane.running
                    && govrun_provider::Catalog::bundled().get(&id).is_none() =>
            {
                self.pane.open_model_list(&id);
            }
            Ok(slash::Slash::Model(Some(id))) => {
                if self.pane.running {
                    info(self, "a turn is running · switch after it".to_string());
                } else if self.key_needed_card(&id) {
                    // Saved; the card asks for the key.
                } else if self.cmds.send(Cmd::Model(id)).is_ok() {
                    self.awaiting += 1;
                }
            }
        }
        None
    }

    /// `/model cost show|update|reset|list`. An update or a reset writes
    /// the user config and reprices the model in use at once.
    fn model_cost(&mut self, arg: model_cost::CostArg) {
        use model_cost::CostArg;
        let bundled = govrun_provider::Catalog::bundled();
        let path = govrun_core::Config::path();
        let lines: Result<Vec<String>, String> = match &arg {
            CostArg::Show(id) => {
                model_cost::show_lines(&govrun_provider::Catalog::for_user(), &bundled, id)
            }
            CostArg::List => {
                let models = govrun_core::Config::load()
                    .map(|c| c.models)
                    .map_err(|e| e.to_string());
                models.map(|m| model_cost::list_lines(&m, &bundled))
            }
            CostArg::Update(id, nums) => match &path {
                Some(p) => model_cost::update_at(p, &bundled, id, nums, &model_cost::today())
                    .map(|l| vec![l]),
                None => Err("could not determine the config directory".to_string()),
            },
            CostArg::Reset(id) => match &path {
                Some(p) => model_cost::reset_at(p, &bundled, id).map(|l| vec![l]),
                None => Err("could not determine the config directory".to_string()),
            },
        };
        let wrote = matches!(arg, CostArg::Update(..) | CostArg::Reset(_)) && lines.is_ok();
        match lines {
            Ok(ls) => {
                for l in ls {
                    self.pane.apply(PaneEvent::Info(l));
                }
            }
            Err(e) => self.pane.apply(PaneEvent::Info(format!("model cost: {e}"))),
        }
        if wrote && self.cmds.send(Cmd::Reprice).is_ok() {
            self.awaiting += 1;
        }
    }

    /// The surroundings of a `/prices` run: the user's own command, so it
    /// runs as outside a session (the agent's shell path is the CLI's).
    fn prices_dirs(&self) -> Option<(std::path::PathBuf, std::path::PathBuf, String, bool)> {
        let config = govrun_core::paths::config_dir()?;
        let data = govrun_core::paths::data_dir()?;
        let user = self
            .user_config
            .as_deref()
            .and_then(|p| setup::read_optional(p).ok().flatten())
            .unwrap_or_default();
        Some((config, data, user, self.offline()))
    }

    /// `/prices`, `/prices all|<provider> ...|reset|show`.
    fn prices_cmd(&mut self, arg: prices_pane::PricesArg) {
        use prices_pane::PricesArg;
        let info = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        let Some((config, data, user, offline)) = self.prices_dirs() else {
            info(self, "prices: no config folder could be found".to_string());
            return;
        };
        let ctx = prices_cli::Ctx {
            config_dir: &config,
            data_dir: &data,
            user_config: &user,
            offline,
            tty: false,
            session: prices_cli::Session::Outside,
            now: chrono::Utc::now(),
        };
        match arg {
            PricesArg::Ask if self.full_ui() => {
                let known = prices_cli::known_providers(&govrun_provider::Catalog::bundled());
                self.pane.open_list(prices_pane::pick_list(&known));
            }
            PricesArg::Ask => info(
                self,
                "prices · /prices all or /prices <provider> ...".to_string(),
            ),
            PricesArg::Show => {
                for l in prices_cli::show_lines(&ctx) {
                    info(self, l);
                }
            }
            PricesArg::Reset => {
                let gate = self.gate_now();
                let mut record = |what: &str| -> Result<(), String> {
                    match &gate {
                        Some(g) => g.record_price_file(what).map_err(|e| e.to_string()),
                        None => Err("no audit for this session".to_string()),
                    }
                };
                let l = match prices_cli::reset_lines(&ctx, Ok(&mut record)) {
                    Ok(l) | Err(l) => l,
                };
                info(self, l);
                if self.cmds.send(Cmd::Reprice).is_ok() {
                    self.awaiting += 1;
                }
            }
            PricesArg::Check(providers) => {
                if self.prices_run.is_some() {
                    info(self, "prices · a check is already running".to_string());
                    return;
                }
                if offline {
                    // One line, no request: the same refusal as the command.
                    let refused = prices_cli::prepare(&ctx, &providers, &mut |_| {
                        Err(govrun_tools::getfile::GetError::Refused("offline".into()))
                    });
                    if let Err((_, l)) = refused {
                        info(self, l);
                    }
                    return;
                }
                let (tx, rx) = std::sync::mpsc::channel();
                let handle = self.runtime.handle().clone();
                std::thread::spawn(move || {
                    let ctx = prices_cli::Ctx {
                        config_dir: &config,
                        data_dir: &data,
                        user_config: &user,
                        offline,
                        tty: false,
                        session: prices_cli::Session::Outside,
                        now: chrono::Utc::now(),
                    };
                    let mut fetch = |req: &govrun_tools::getfile::Request<'_>| {
                        handle.block_on(govrun_tools::getfile::get_file(
                            req,
                            govrun_provider::prices::FILE_CAP,
                            std::time::Duration::from_secs(20),
                            &govrun_tools::getfile::Seam::default(),
                        ))
                    };
                    let r = prices_cli::prepare(&ctx, &providers, &mut fetch).map_err(|(_, l)| l);
                    let _ = tx.send(r);
                });
                self.prices_run = Some(rx);
                self.awaiting += 1;
                info(self, "prices · reading the price file".to_string());
            }
        }
    }

    /// A finished `/prices` read: the table, then the apply list.
    fn poll_prices(&mut self) -> bool {
        let got = match &self.prices_run {
            Some(rx) => match rx.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("prices · the check stopped".to_string())
                }
            },
            None => return false,
        };
        self.prices_run = None;
        self.awaiting = self.awaiting.saturating_sub(1);
        match got {
            Err(l) => self.pane.apply(PaneEvent::Info(l)),
            // Full screen the table is drawn under the apply list's
            // choices; the transcript gets the outcome once chosen.
            Ok(p) if self.full_ui() && !p.cmp.changes.is_empty() => {
                self.pane.open_list(prices_pane::apply_list(&p));
                self.prices_pending = Some(p);
            }
            Ok(p) => {
                for l in &p.lines {
                    self.pane.apply(PaneEvent::Info(l.clone()));
                }
                if p.cmp.changes.is_empty() {
                    self.pane.apply(PaneEvent::Info(
                        "prices are current · nothing to apply".into(),
                    ));
                } else {
                    self.pane.apply(PaneEvent::Info(
                        "nothing applied · govrun prices check in a terminal applies them".into(),
                    ));
                }
            }
        }
        true
    }

    /// The apply list's answer ([`prices_pane::choice_of`]): the chosen
    /// changes go to the price file, audited first, and the model in use
    /// is repriced at once.
    fn prices_apply(&mut self, key: &str) {
        let info = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        let Some(p) = self.prices_pending.take() else {
            info(
                self,
                "prices · nothing to apply · /prices checks first".to_string(),
            );
            return;
        };
        let Some(choice) = prices_pane::choice_of(key) else {
            info(self, "skipped · nothing changed".to_string());
            return;
        };
        let chosen = prices_pane::chosen(&p, &choice);
        if chosen.is_empty() {
            info(self, "nothing chosen · nothing changed".to_string());
            return;
        }
        let Some((config, data, user, offline)) = self.prices_dirs() else {
            info(self, "prices: no config folder could be found".to_string());
            return;
        };
        let ctx = prices_cli::Ctx {
            config_dir: &config,
            data_dir: &data,
            user_config: &user,
            offline,
            tty: false,
            session: prices_cli::Session::Outside,
            now: chrono::Utc::now(),
        };
        let gate = self.gate_now();
        let mut record = |what: &str| -> Result<(), String> {
            match &gate {
                Some(g) => g.record_price_file(what).map_err(|e| e.to_string()),
                None => Err("no audit for this session".to_string()),
            }
        };
        match prices_cli::apply(&ctx, &p, &chosen, &mut record) {
            Ok(l) => {
                info(self, l);
                info(
                    self,
                    "the new prices count from this session's next call".to_string(),
                );
                if self.cmds.send(Cmd::Reprice).is_ok() {
                    self.awaiting += 1;
                }
            }
            Err(l) => info(self, l),
        }
    }

    /// `/copy`: the last answer, the n-th from the end, or everything.
    fn copy(&mut self, arg: slash::CopyArg) {
        let line = match copy::transcript_text(&self.pane.items, arg) {
            Some(text) => self.copy_text(&text),
            None if arg == slash::CopyArg::All => "nothing to copy yet".to_string(),
            None => "no such answer · /copy, /copy all or /copy <n>".to_string(),
        };
        // A copy that worked is a notice; a failure or a usage line stays.
        if copy::is_copy_result(&line) {
            self.pane.apply(PaneEvent::Notice(line));
        } else {
            self.pane.apply(PaneEvent::Info(line));
        }
    }

    /// Puts `text` on the clipboard; the Info line saying how it went.
    /// In a launcher tile the terminal is the launcher's, so OSC 52 is
    /// used only when no clipboard program exists.
    pub fn copy_text(&mut self, text: &str) -> String {
        let osc = !self.pane.info.hosted;
        let r = match self.clipboard.as_mut() {
            Some(io) => copy::copy_with(io.as_mut(), std::env::consts::OS, text, osc),
            None => copy::copy_with(&mut copy::SystemClipboard, std::env::consts::OS, text, osc),
        };
        copy::copied_line(text, &r)
    }

    /// `/mouse on|off`: mouse capture for the rest of the session.
    /// `/transcript quiet|rows`: how tool calls show, saved as `[ui]
    /// transcript` in the user's config; bare, the setting.
    fn transcript(&mut self, rows: Option<bool>) {
        let line = match rows {
            None => self.pane.transcript_status(),
            Some(rows) => {
                self.pane.set_transcript_rows(rows);
                let word = if rows { "rows" } else { "quiet" };
                let saved = match self.user_config.clone() {
                    Some(path) => setup::update_toml_file(&path, "", "ui", &[("transcript", word)]),
                    None => Err("no config folder".to_string()),
                };
                match saved {
                    Ok(()) => format!("{} · saved to your config", pane::transcript_line(rows)),
                    Err(e) => format!(
                        "{} · for this session, not saved: {}",
                        pane::transcript_line(rows),
                        pane::shown(&e)
                    ),
                }
            }
        };
        self.pane.apply(PaneEvent::Info(line));
    }

    /// `/notify on|off`: the bell and the desktop notice on or off now,
    /// saved as `[notify] bell` and `desktop` in the user's config; bare,
    /// the state.
    fn notify_slash(&mut self, on: Option<bool>) {
        let line = match on {
            None => notify::state_line(self.notify.config()),
            Some(on) => {
                self.notify.set_on(on);
                let state = notify::state_line(self.notify.config());
                let saved = match self.user_config.clone() {
                    Some(path) => notify::save(&path, on),
                    None => Err("no config folder".to_string()),
                };
                match saved {
                    Ok(()) => format!("{state} · saved to your config"),
                    Err(e) => format!("{state} · for this session, not saved: {}", pane::shown(&e)),
                }
            }
        };
        self.pane.apply(PaneEvent::Info(line));
    }

    fn mouse(&mut self, on: bool) {
        let mut out = std::io::stdout();
        // Grown into the launcher, this terminal is the launcher's: the
        // tile's screen keeps the mouse as the launcher set it.
        let set = if self.grown.is_some() {
            Ok(())
        } else {
            term::set_mouse(&mut out, on)
        };
        let line = match set {
            Ok(()) if on => {
                "mouse captured · drag to select and copy · /mouse off releases it".to_string()
            }
            Ok(()) => "mouse released · select text with the terminal · /mouse on takes it back"
                .to_string(),
            Err(e) => format!("mouse unchanged: {e}"),
        };
        self.pane.mouse_off = !on;
        self.pane.apply(PaneEvent::Info(line));
    }

    /// Reads the shell's folder and its branch again, at most once a
    /// second unless `now` (a bash call just ended). True when it changed.
    fn refresh_place(&mut self, now: bool) -> bool {
        let due = self
            .place_at
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1));
        if !now && !due {
            return false;
        }
        self.place_at = Some(std::time::Instant::now());
        let cwd = self
            .extensions
            .lock()
            .ok()
            .and_then(|e| e.fence.as_ref().map(|f| f.shell_cwd()))
            .unwrap_or_else(|| self.workspace.clone());
        let home = govrun_core::paths::user_home();
        let next = Some((
            place::home_short(&cwd, home.as_deref()),
            place::branch_of(&cwd),
        ));
        if self.pane.place == next {
            return false;
        }
        self.pane.place = next;
        true
    }

    /// `/roots`: the folders the agent may read; `forget` drops this
    /// session's grants.
    fn roots(&mut self, forget: bool) {
        let fence = self.extensions.lock().ok().and_then(|e| e.fence.clone());
        let lines = roots_lines(&self.workspace, fence.as_ref(), forget);
        for l in lines {
            self.pane.apply(PaneEvent::Info(l));
        }
    }

    /// `/egress`: the hosts bash reaches without the floor asking and
    /// the floor acknowledgements in force, yours and what the
    /// repository proposes. `confirm` applies the repository's proposals
    /// in this repository (saved in the user config, `[egress]
    /// confirmed`); a changed proposal needs a new confirm.
    /// `/behaviour`: each rule, its setting and where it came from, and how
    /// often it triggered today in this session.
    fn behaviour_cmd(&mut self) {
        let Some(gate) = self.gate.lock().ok().map(|g| g.clone()) else {
            return;
        };
        let events = self.audit.read_task(self.task_id).unwrap_or_default();
        for l in behaviour_lines(gate.behaviour(), &events, chrono::Local::now().date_naive()) {
            self.pane.apply(PaneEvent::Info(l));
        }
    }

    /// `/model confirm`: the model or provider the repository's policy
    /// names is used in this repository from now on (saved in the user
    /// config, one row in the audit), and the session switches to it.
    fn model_confirm(&mut self) {
        let choice = self.decision_choice();
        let (Some(key), Some(name)) =
            (choice.proposal_key(&self.workspace), choice.proposal_name())
        else {
            self.pane.apply(PaneEvent::Info(
                "this repository names no model or provider to confirm".to_string(),
            ));
            return;
        };
        let saved = setup::save_repo_model_confirmed(&self.decision_places(), &key);
        if let Some(gate) = self.gate.lock().ok().map(|g| g.clone()) {
            gate.repo_model_confirmed(&name);
        }
        let mut line = format!("model {name} confirmed for this repository");
        if let Err(e) = saved {
            line.push_str(&format!(" · not saved: {}", pane::shown(&e)));
        }
        self.pane.apply(PaneEvent::Info(line));
        let Some(id) = choice.proposed_model.clone() else {
            return;
        };
        if self.pane.running {
            self.pane.apply(PaneEvent::Info(
                "a turn is running · switch after it".to_string(),
            ));
        } else if !self.key_card_for(&id, false) && self.cmds.send(Cmd::Model(id)).is_ok() {
            self.awaiting += 1;
        }
    }

    fn egress_cmd(&mut self, confirm: bool) {
        let Some(gate) = self.gate.lock().ok().map(|g| g.clone()) else {
            return;
        };
        let lines = if confirm {
            let policy = gate.policy();
            if !policy.has_repo_proposals() {
                vec!["this repository proposes no hosts or floor acknowledgements".to_string()]
            } else if gate.repo_confirmed() {
                vec!["this repository's proposals are already confirmed".to_string()]
            } else {
                let key = policy.repo_confirm_key(&self.workspace);
                let saved = setup::save_repo_egress_confirmed(&self.decision_places(), &key);
                gate.confirm_repo_proposals();
                let mut line =
                    "repository proposals confirmed for this repository · they apply from the next call"
                        .to_string();
                if let Err(e) = saved {
                    line.push_str(&format!(" · not saved: {}", pane::shown(&e)));
                }
                let mut out = vec![line];
                out.extend(egress_lines(policy, true));
                out
            }
        } else {
            egress_lines(gate.policy(), gate.repo_confirmed())
        };
        for l in lines {
            self.pane.apply(PaneEvent::Info(l));
        }
    }

    /// True once `n n` or `/launcher` asked to grow into the launcher in
    /// this terminal, until the terminal loop does it.
    pub fn grow_pending(&self) -> bool {
        self.grow_wanted
    }

    /// Handles one pane action. `Some(finish)` when it ends the session.
    pub fn act(&mut self, a: PaneAction) -> Option<Finish> {
        self.last_activity = std::time::Instant::now();
        // The proactive rating line was dismissed by another key.
        if std::mem::take(&mut self.pane.rate_dismissed) {
            self.learning_skip();
        }
        let out = self.act_on(a);
        self.decide_card_due();
        out
    }

    /// The `/decide` card set aside for its decision list comes back once
    /// nothing it waits on is open (no list, no key card, no key run),
    /// with or without a pick.
    fn decide_card_due(&mut self) {
        if self.pane.decide_held.is_some()
            && self.pane.decision_pick.is_none()
            && self.pane.list.is_none()
            && self.pane.key_card.is_none()
            && self.key_run.is_none()
        {
            self.restore_decide_card();
        }
    }

    fn act_on(&mut self, a: PaneAction) -> Option<Finish> {
        // The `/cd` question is modal: nothing starts until it is answered.
        if matches!(
            a,
            PaneAction::Submit(_) | PaneAction::Run(_) | PaneAction::Slash(_)
        ) && self.cd_modal()
        {
            return None;
        }
        match a {
            PaneAction::None => None,
            PaneAction::Submit(t) => {
                self.submit(&t);
                None
            }
            PaneAction::PasteImage => {
                self.paste_image();
                None
            }
            a @ (PaneAction::VoiceStart
            | PaneAction::VoiceStop
            | PaneAction::VoiceCancel
            | PaneAction::VoiceInstall) => {
                self.voice_act(a);
                None
            }
            PaneAction::Attach(path) => {
                self.attach_confirmed(&path);
                None
            }
            PaneAction::Slash(t) => self.slash(&t),
            PaneAction::Copy(text) => {
                let line = self.copy_text(&text);
                // A copy that worked is a notice; a failure stays.
                if copy::is_copy_result(&line) {
                    self.pane.apply(PaneEvent::Notice(line));
                } else {
                    self.pane.apply(PaneEvent::Info(line));
                }
                None
            }
            PaneAction::Run(command) => {
                self.run(&command);
                None
            }
            PaneAction::Rate(v) => {
                self.learning_rate(Some(&v.to_string()));
                None
            }
            PaneAction::RateSkip => {
                self.learning_skip();
                None
            }
            PaneAction::Cancel => {
                self.cancel();
                None
            }
            PaneAction::Answer { ask_id, allow } => {
                self.answer(&ask_id, allow);
                None
            }
            PaneAction::Reply { ask_id, reply } => {
                // A `/command` typed at `what is missing?` runs as itself.
                if let govrun_tools::tools::ask_user::Reply::Text(t) = &reply
                    && ask_id == goal::MISSING_ASK
                    && t.trim_start().starts_with('/')
                {
                    return self.goal_missing_slash(t.trim());
                }
                self.reply_question(&ask_id, reply);
                None
            }
            PaneAction::Remember { ask_id, project } => {
                self.remember(&ask_id, project);
                None
            }
            PaneAction::ConfirmRule { ask_id } => {
                self.confirm_rule(&ask_id);
                None
            }
            PaneAction::ListPick { kind, key } => {
                self.list_pick(kind, &key);
                None
            }
            PaneAction::SessionKey { var, model, key } => {
                self.keep_session_key(&var, &model, &key);
                None
            }
            PaneAction::SaveDelegation(d) => {
                self.save_delegation(d);
                None
            }
            PaneAction::DecideAsk(arg) => {
                if self.pane.decision.is_some() && self.decide_blocked().is_none() {
                    self.pane.decide_held = None;
                    self.decide_cmd(Ok(arg));
                } else {
                    // Unavailable, unconfirmed or none: the card stays,
                    // the question in it, row 1 saying why.
                    self.restore_decide_card();
                }
                None
            }
            PaneAction::DecisionPick(pick) => {
                let arg = match pick {
                    Some(id) => slash::DecisionArg::Pick(id),
                    None => slash::DecisionArg::Off,
                };
                self.decision_cmd(arg);
                None
            }
            PaneAction::DelegationKept => {
                if let Some(id) = self.pane.decision.clone() {
                    let card = delegcard::DelegationCard::new(&id, &Default::default(), None);
                    let line = card.cancel_line(&self.routing.delegation());
                    self.pane.apply(PaneEvent::Info(line));
                }
                None
            }
            PaneAction::ListKey { kind, key, ch } => {
                if kind == list::ListKind::App && ch == appcard::RETRY_KEY {
                    self.app_retry();
                } else if kind == list::ListKind::Memory && ch == 'x' {
                    if self.pane.running {
                        self.pane.apply(PaneEvent::Info(
                            "a turn is running · forget after it".to_string(),
                        ));
                    } else {
                        self.refresh_memory(Some(key));
                    }
                } else if kind == list::ListKind::Notes && ch == 'x' {
                    if self.pane.running {
                        self.pane.apply(PaneEvent::Info(
                            "a turn is running · clear after it".to_string(),
                        ));
                    } else if self.cmds.send(Cmd::ClearNote(key)).is_ok() {
                        self.awaiting += 1;
                    }
                }
                None
            }
            PaneAction::Exit { interrupted } => Some(if interrupted {
                Finish::Interrupted
            } else {
                Finish::Completed
            }),
        }
    }

    /// Reads the facts off the UI thread (forgetting `forget` first) and
    /// hands them to the pane's `/memory` list.
    fn refresh_memory(&mut self, forget: Option<String>) {
        let tx = self.events_tx.clone();
        let memory = self.memory.clone();
        self.pane.memory_pending = true;
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            if let Some(id) = forget {
                // A retraction: the store appends a tombstone, so the text
                // stays in the journal until it is compacted.
                let line = match (memory.forget)(&id) {
                    Ok(true) => MEMORY_HIDDEN.to_string(),
                    Ok(false) => "memory: that fact is already gone".to_string(),
                    Err(e) => format!("memory: {e}"),
                };
                let _ = tx.send(PaneEvent::Info(line));
            }
            let _ = tx.send(PaneEvent::MemoryList((memory.list)()));
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    /// `/learn deep`: asks first, since it makes a model call.
    fn learn_deep_ask(&mut self) {
        if self.pane.running {
            self.pane.apply(PaneEvent::Info(
                "a turn is running · /learn deep after it".to_string(),
            ));
            return;
        }
        self.pane.apply(PaneEvent::Ask(govrun_agent::AskView {
            ask_id: LEARN_DEEP_ASK.to_string(),
            subject: String::new(),
            tool: "learn".to_string(),
            summary: format!(
                "learn deep · one call to {} over the /learn report",
                self.pane.totals.model
            ),
            reason: Some("uses the model and is audited · y runs it, n cancels".to_string()),
            decision: None,
        }));
    }

    /// Answers `/learn deep`'s question; false when `ask_id` is not it.
    fn learn_deep_answer(&mut self, ask_id: &str, allow: bool) -> bool {
        if ask_id != LEARN_DEEP_ASK {
            return false;
        }
        self.pane.drop_ask(ask_id);
        if self.pane.ask.is_none() {
            self.pane.state_word = "ready".to_string();
        }
        if !allow {
            self.pane.apply(PaneEvent::Info(
                "learn deep: cancelled · no model call".to_string(),
            ));
        } else if self.cmds.send(Cmd::LearnDeep).is_ok() {
            self.awaiting += 1;
            self.pane
                .apply(PaneEvent::Info("learn deep: asking the model".to_string()));
        }
        true
    }

    /// `/learn`: the offline analysis off the UI thread, saved for
    /// `/learn apply`, then the proposal list.
    fn learn_analyse(&mut self) {
        let tx = self.events_tx.clone();
        let ws = self.workspace.clone();
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            let since = Some(chrono::Duration::days(30));
            match govrun_learn::Inputs::load(&ws, since, chrono::Utc::now()) {
                Ok(inputs) => {
                    let report = govrun_learn::Learner::analyse(&inputs);
                    if ws.join(".govrun").is_dir() {
                        let _ = govrun_learn::save_report(&ws, &inputs.fingerprint, &report);
                    }
                    let rows = report
                        .findings
                        .iter()
                        .enumerate()
                        .map(|(i, f)| pane::LearnRow {
                            number: i + 1,
                            kind: f.kind.word().to_string(),
                            text: f.title.clone(),
                            saving_tokens: f.saving_tokens,
                        })
                        .collect();
                    let _ = tx.send(PaneEvent::LearnList(rows));
                    // The learning record's section, when it
                    // holds rows.
                    let recorded = govrun_learn::record::load(&ws);
                    if !recorded.is_empty() {
                        for l in govrun_learn::record::render(&recorded) {
                            let _ = tx.send(PaneEvent::Info(l));
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(PaneEvent::Info(format!("learn: {e}")));
                }
            }
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    /// `/lessons`: the lessons this repo's history holds, one plain line
    /// each (count, last date, records); no model call, nothing written.
    fn lessons_list(&mut self) {
        let tx = self.events_tx.clone();
        let ws = self.workspace.clone();
        let since = chrono::Duration::days(LessonsCfg::load(&ws).since_days);
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            match govrun_learn::Lessons::load(&ws, Some(since), chrono::Utc::now()) {
                Ok((inputs, audit)) => {
                    let lessons = govrun_learn::Lessons::distil(&inputs, &audit);
                    for line in govrun_learn::Lessons::render_list(&lessons).lines() {
                        let _ = tx.send(PaneEvent::Info(line.to_string()));
                    }
                }
                Err(e) => {
                    let _ = tx.send(PaneEvent::Info(format!("lessons: {e}")));
                }
            }
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    /// `/learn apply N`: the saved report, only while the history it came
    /// from is unchanged; audited, noted in the session, L1 rebuilt.
    fn learn_apply(&mut self, nums: Vec<usize>) {
        let ws = self.workspace.clone();
        let sink = self.sink.clone();
        let cmds = self.cmds.clone();
        let task_id = self.task_id;
        let session = self.pane.info.session.clone();
        let turn = self.pane.turn;
        // Loading the history and writing the files run off the UI thread.
        self.read_off_thread(move || {
            let since = Some(chrono::Duration::days(30));
            let inputs = match govrun_learn::Inputs::load(&ws, since, chrono::Utc::now()) {
                Ok(i) => i,
                Err(e) => return vec![format!("learn: {e}")],
            };
            let report = match govrun_learn::load_saved(&ws) {
                Some(s) if s.fingerprint == inputs.fingerprint => s.report,
                _ => return vec!["learn: report changed · run /learn again".to_string()],
            };
            match govrun_learn::Learner::apply(&report, &nums, &ws) {
                Ok(applied) => {
                    for kind in &applied.events {
                        let _ = sink.append(&Event {
                            prev: None,
                            id: Uuid::new_v4(),
                            task_id,
                            at: chrono::Utc::now(),
                            kind: kind.clone(),
                        });
                    }
                    let _ = govrun_learn::Learner::log_note(&ws, &session, turn, &applied);
                    let _ = cmds.send(Cmd::RefreshPrefix);
                    applied.render().lines().map(str::to_string).collect()
                }
                Err(e) => vec![format!("learn: {e}")],
            }
        });
    }

    /// `/run <name> <goal>`: the plan file under `.govrun/plans/`, run by
    /// the team; its line lands in the drawer.
    fn run_plan(&mut self, name: &str, goal: &str) {
        let Some(team) = self.team.clone() else {
            self.pane.apply(PaneEvent::Info(
                "run: the team is off ([team] enabled = false)".to_string(),
            ));
            return;
        };
        let path = self
            .workspace
            .join(".govrun")
            .join("plans")
            .join(format!("{name}.toml"));
        if !path.is_file() {
            self.pane.apply(PaneEvent::Info(format!(
                "run: no plan .govrun/plans/{name}.toml"
            )));
            return;
        }
        let tx = self.events_tx.clone();
        let goal = goal.to_string();
        let cancel = self
            .cancel
            .lock()
            .map(|c| c.child_token())
            .unwrap_or_default();
        self.pane.plan_line = Some(format!("plan {name} · running"));
        self.runtime.spawn(async move {
            match team.run_plan_file(&path, &goal, cancel).await {
                Ok(run) => {
                    let _ = tx.send(PaneEvent::PlanLine(run.line()));
                    for l in run.render().lines() {
                        let _ = tx.send(PaneEvent::Info(l.to_string()));
                    }
                }
                Err(e) => {
                    let _ = tx.send(PaneEvent::PlanLine(format!(
                        "plan {} · {e}",
                        path.display()
                    )));
                }
            }
        });
    }

    /// The model choice as the decision slot reads it.
    fn decision_choice(&self) -> setup::Choice {
        setup::Choice::load_from(
            &self.workspace.join(setup::POLICY_FILE),
            self.user_config.as_deref(),
        )
    }

    /// Where the decision slot saves.
    fn decision_places(&self) -> setup::Places {
        setup::Places {
            policy: self.workspace.join(setup::POLICY_FILE),
            user: self.user_config.clone(),
        }
    }

    /// The decision model in the slot (its catalog id), if any.
    pub fn decision_id(&self) -> Option<&str> {
        self.pane.decision.as_deref()
    }

    /// The offline profile is on for the LLM now running (see
    /// [`setup::offline_profile`]).
    fn offline(&self) -> bool {
        let user = self
            .user_config
            .as_deref()
            .and_then(|p| setup::read_optional(p).ok().flatten());
        setup::offline_profile(&self.pane.totals.model, user.as_deref())
    }

    /// The decision slot at start: the choice's `[decision] model`, with
    /// one line when it cannot stand (the offline profile, an unknown id,
    /// a missing key). The LLM is never touched.
    fn start_decision(&mut self, llm: &str) {
        let choice = self.decision_choice();
        let Some(id) = choice.decision.clone() else {
            return;
        };
        let user = self
            .user_config
            .as_deref()
            .and_then(|p| setup::read_optional(p).ok().flatten());
        if setup::offline_profile(llm, user.as_deref()) {
            self.pane.notice(setup::DECISION_OFFLINE);
            return;
        }
        if let Err(line) = self.set_decision(&id, &choice, false) {
            self.pane.items.push(pane::Item::Info(line));
        }
    }

    /// Builds the client for decision model `id` (the `[[decision]]`
    /// table, never the LLM table) and fills the slot. `Err` is the line
    /// saying why not; the slot is left as it was.
    ///
    /// `by_user` is a pick the user just made; otherwise a model the
    /// repository's policy names is not asked about anything until the
    /// user confirms it once for this repository (`/decide confirm`).
    fn set_decision(
        &mut self,
        id: &str,
        choice: &setup::Choice,
        by_user: bool,
    ) -> Result<(), String> {
        let Some(row) = setup::decision_row(id) else {
            return Err(format!(
                "decision model {} is not in the catalog · /model lists the decision models",
                pane::shown(id)
            ));
        };
        let var = setup::decision_key_var(&row, choice);
        let client = (self.decision_factory)(&row, &var)
            .map_err(|e| format!("decision model {} not set · {}", row.id, pane::shown(&e)))?;
        self.decision = Some(client.clone());
        self.pane.decision = Some(row.id.clone());
        let user = self.user_text();
        let (delegation, warnings) = setup::read_delegation(user.as_deref(), &row.id);
        let unconfirmed = !by_user
            && choice.decision_from_repo
            && choice.decision.as_deref() == Some(row.id.as_str())
            && !setup::repo_decision_confirmed(user.as_deref(), &self.workspace, &row.id);
        // The confirmation state first: a model the repository named is
        // never callable, not even for a moment, before the user confirms.
        self.routing.set_unconfirmed(unconfirmed);
        self.routing.set_delegation(delegation);
        self.routing
            .set_checkpoint(setup::decision_checkpoint(user.as_deref()));
        self.routing.set_tool(setup::decision_tool(user.as_deref()));
        self.routing
            .set_review(setup::decision_review(user.as_deref()));
        // A new pick or key: calls may go out again.
        self.routing.set_available();
        self.routing.set_model(Some(client));
        for w in warnings {
            self.pane.items.push(pane::Item::Info(w));
        }
        if unconfirmed {
            self.pane.items.push(pane::Item::Info(format!(
                "decision model {} is named by {} · it is not asked about anything until you confirm it for this repository: /decide confirm",
                row.id,
                setup::POLICY_FILE
            )));
        }
        self.slot_changed();
        Ok(())
    }

    /// The decision routing every gate of the session reads.
    pub fn decision_routing(&self) -> &govrun_govern::DecisionRouting {
        &self.routing
    }

    /// The user's config text, when it can be read.
    fn user_text(&self) -> Option<String> {
        self.user_config
            .as_deref()
            .and_then(|p| setup::read_optional(p).ok().flatten())
    }

    /// The header's words for the decision model's delegation (`answers
    /// low`), none in annotate or while the model waits for a confirmation.
    fn routing_changed(&mut self) {
        self.decision_unavailable = self.routing.unavailable().is_some();
        self.pane.decision_mode = match self.pane.decision {
            Some(_) if self.decision_unavailable => Some("unavailable".to_string()),
            Some(_) if !self.routing.unconfirmed() => {
                self.routing.header_words().map(str::to_string)
            }
            _ => None,
        };
        // Review on with a model picked: said in the status area and the
        // drawer's Decisions header.
        self.pane.decision_review = self.pane.decision.is_some() && self.routing.review();
        if self.pane.decision_review {
            self.pane.decision_mode = Some(match self.pane.decision_mode.take() {
                Some(m) => format!("{m} · {REVIEW_ON}"),
                None => REVIEW_ON.to_string(),
            });
        }
        self.pane.mark_changed();
    }

    /// A line naming what the decision model may do now.
    fn delegation_line(&self) -> String {
        let Some(id) = self.pane.decision.clone() else {
            return "no decision model · /decide model <id> picks one".to_string();
        };
        let short = govrun_core::decision_short(&id);
        if self.routing.unconfirmed() {
            return format!(
                "decision model {id} waits for /decide confirm · it is not asked about anything yet"
            );
        }
        let d = self.routing.delegation();
        let what = match self.routing.effective_level() {
            govrun_govern::DelegateLevel::Annotate => {
                format!("{short} annotates every ask · you answer them")
            }
            l => format!(
                "{short} answers {} asks at {} or above · the rest wait for you",
                if l == govrun_govern::DelegateLevel::Low {
                    "low-risk"
                } else {
                    "low and medium-risk"
                },
                govrun_core::hundredths(
                    (govrun_govern::decide::clamp_confidence(d.min_confidence) * 100.0).round()
                        as u8
                )
            ),
        };
        match self.routing.forbidden() {
            Some(why) if d.level != govrun_govern::DelegateLevel::Annotate => {
                format!("{what} · {why}")
            }
            _ => what,
        }
    }

    /// Opens the delegation card for the decision model in the slot.
    fn open_delegation_card(&mut self) {
        let Some(id) = self.pane.decision.clone() else {
            self.pane.apply(PaneEvent::Info(
                "no decision model · /decide model <id> picks one".to_string(),
            ));
            return;
        };
        let card = delegcard::DelegationCard::new(
            &id,
            &self.routing.delegation(),
            self.routing.forbidden(),
        );
        self.pane.open_deleg_card(card);
    }

    /// Saves `d` for the decision model in the slot (user config only)
    /// and applies it now, with one line.
    pub fn save_delegation(&mut self, d: govrun_govern::Delegation) {
        let Some(id) = self.pane.decision.clone() else {
            return;
        };
        let saved = setup::save_delegation(&self.decision_places(), &id, &d);
        self.routing.set_delegation(d);
        self.routing_changed();
        let mut line = self.delegation_line();
        if let Err(e) = saved {
            line.push_str(&format!(" · not saved: {e}"));
        }
        self.pane.apply(PaneEvent::Info(line));
    }

    /// `/decide model [<id>]`, `/decide off`, `/decide test`, `/decide delegate`, `/decide confirm`.
    fn decision_cmd(&mut self, arg: slash::DecisionArg) {
        use slash::DecisionArg;
        let info = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        match arg {
            DecisionArg::List => {
                if self.offline() {
                    info(self, setup::DECISION_OFFLINE.to_string());
                    return;
                }
                self.pane.open_decision_pick();
            }
            DecisionArg::Off => {
                let places = self.decision_places();
                let line = match setup::save_decision(&places, None, false) {
                    Err(e) => format!("decision model off · not saved: {e}"),
                    // The repository's policy still names one: it wins at
                    // the next start, as `[model]` does.
                    Ok(()) if self.decision_choice().decision.is_some() => format!(
                        "decision model off for this session · {} still names one",
                        setup::POLICY_FILE
                    ),
                    Ok(()) => "decision model off".to_string(),
                };
                self.clear_decision(line, true);
            }
            DecisionArg::Pick(id) => self.pick_decision(&id),
            DecisionArg::Test => self.decision_test(),
            DecisionArg::Delegate(None) => {
                if self.full_ui() {
                    self.open_delegation_card();
                } else {
                    let line = self.delegation_line();
                    info(self, line);
                }
            }
            DecisionArg::Delegate(Some(word)) => match govrun_govern::DelegateLevel::parse(&word) {
                Some(level) if self.pane.decision.is_some() => {
                    let d = govrun_govern::Delegation {
                        level,
                        ..self.routing.delegation()
                    };
                    self.save_delegation(d);
                }
                Some(_) => info(
                    self,
                    "no decision model · /decide model <id> picks one".to_string(),
                ),
                None => info(
                    self,
                    format!(
                        "/decide delegate {} · use annotate, low or medium",
                        pane::shown(&word)
                    ),
                ),
            },
            DecisionArg::Confirm => self.confirm_decision(),
            DecisionArg::Review(word) => self.review_cmd(word.as_deref()),
        }
    }

    /// `/decide review [on|off]`: prints the state, or sets it for the
    /// session and saves it (`[decision] review`, user config only). On
    /// needs a decision model. Each change writes a `decide` Flag row.
    fn review_cmd(&mut self, word: Option<&str>) {
        let on = match word {
            None => {
                let line = if self.routing.review() && self.pane.decision.is_some() {
                    let (asked, held) = self.routing.review_counts();
                    review_on_line(asked, held)
                } else {
                    REVIEW_OFF_LINE.to_string()
                };
                self.pane.apply(PaneEvent::Info(line));
                return;
            }
            Some("on") => true,
            Some("off") => false,
            Some(other) => {
                self.pane.apply(PaneEvent::Info(format!(
                    "/decide review {} · use on or off",
                    pane::shown(other)
                )));
                return;
            }
        };
        if on && self.pane.decision.is_none() {
            self.pane
                .apply(PaneEvent::Info(REVIEW_NEEDS_MODEL.to_string()));
            return;
        }
        let changed = self.routing.review() != on;
        self.routing.set_review(on);
        let saved = setup::save_decision_review(&self.decision_places(), on);
        if changed && let Ok(g) = self.gate.lock() {
            g.review_flag(on);
        }
        self.routing_changed();
        let mut line = if on {
            let (asked, held) = self.routing.review_counts();
            review_on_line(asked, held)
        } else {
            REVIEW_OFF_LINE.to_string()
        };
        if let Err(e) = saved {
            line.push_str(&format!(" · not saved: {e}"));
        }
        self.pane.apply(PaneEvent::Info(line));
    }

    /// `/decide confirm`: the decision model the repository's policy
    /// named may be asked from now on, in this repository (saved in the
    /// user config).
    fn confirm_decision(&mut self) {
        let Some(id) = self.pane.decision.clone() else {
            self.pane.apply(PaneEvent::Info(
                "no decision model · /decide model <id> picks one".to_string(),
            ));
            return;
        };
        if !self.routing.unconfirmed() {
            let line = format!("decision model {id} needs no confirmation here");
            self.pane.apply(PaneEvent::Info(line));
            return;
        }
        let saved =
            setup::save_repo_decision_confirmed(&self.decision_places(), &self.workspace, &id);
        self.routing.set_unconfirmed(false);
        self.routing_changed();
        let mut line = format!(
            "decision model {id} confirmed for this repository · {}",
            self.delegation_line()
        );
        if let Err(e) = saved {
            line.push_str(&format!(" · not saved: {e}"));
        }
        self.pane.apply(PaneEvent::Info(line));
    }

    /// Picks decision model `id` into the slot and saves `[decision]
    /// model` in the user's config (never the repository's policy). The LLM slot is never touched. A key that is not set
    /// opens the "key needed" card (the pick saved first, as for an LLM).
    fn pick_decision(&mut self, id: &str) {
        let info = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        if self.offline() {
            info(self, setup::DECISION_OFFLINE.to_string());
            return;
        }
        let Some(row) = setup::decision_row(id) else {
            info(
                self,
                format!(
                    "decision model {} is not in the catalog · /model lists the decision models",
                    pane::shown(id)
                ),
            );
            return;
        };
        let choice = self.decision_choice();
        let var = setup::decision_key_var(&row, &choice);
        let places = self.decision_places();
        if self.full_ui() && govrun_core::session_keys::env_var(&var).is_none() {
            // Nothing is saved until the key is there: Esc on the card
            // leaves the slot, and the next start, as they were.
            let shell = keycard::Shell::detect(&|k: &str| std::env::var(k).ok());
            self.pane
                .open_key_card(keycard::KeyCard::for_decision(&var, &row.id, shell));
            return;
        }
        match self.set_decision(&row.id, &choice, true) {
            Ok(()) => {
                let saved = setup::save_decision(&places, Some(&row.id), false);
                let mut line = format!(
                    "decision model {} · answers beside {} · the LLM stays",
                    row.id, self.pane.totals.model
                );
                if let Err(e) = saved {
                    line.push_str(&format!(" · not saved: {e}"));
                }
                info(self, line);
                self.after_decision_pick();
            }
            Err(line) => info(self, line),
        }
    }

    /// Writes the slot's `DecisionSlot` audit row (the launcher's column
    /// shows the pair from it) and puts it on the status line.
    fn slot_changed(&mut self) {
        self.routing_changed();
        self.pane.status.decision = self.pane.decision.clone();
        if let Ok(g) = self.gate.lock() {
            g.decision_slot(self.pane.decision.as_deref());
        }
    }

    /// Empties the decision slot, with `line`.
    /// `asked`: a command the user typed cleared it (its line stays in the
    /// transcript); otherwise the offline profile did (a notice).
    fn clear_decision(&mut self, line: String, asked: bool) {
        let had = self.decision.is_some() || self.pane.decision.is_some();
        self.decision = None;
        self.pane.decision = None;
        self.routing.set_model(None);
        self.routing.set_unconfirmed(false);
        self.routing_changed();
        if had {
            self.slot_changed();
        }
        // Cleared by the offline profile, not asked for: a notice.
        if !asked {
            self.pane.notice(line);
        } else {
            self.pane.apply(PaneEvent::Info(line));
        }
    }

    /// The LLM changed (`/model`): when the new one puts the session under
    /// the offline profile, the decision slot is cleared, with one line.
    fn follow_llm_for_decision(&mut self) -> bool {
        if self.pane.totals.model == self.decision_llm {
            return false;
        }
        self.decision_llm = self.pane.totals.model.clone();
        if self.decision.is_none() || !self.offline() {
            return false;
        }
        self.clear_decision(setup::DECISION_OFFLINE.to_string(), false);
        true
    }

    /// `/decide <question> | <form> [@…]`: one question to the decision
    /// model, off the UI thread. The answer is one muted `decided:` line
    /// in the transcript and the same line in the model's context at its
    /// next step; the call is audited (purpose `user`) and counted in the
    /// spend. Nothing acts on the answer.
    fn decide_cmd(&mut self, arg: Result<slash::DecideArg, String>) {
        let arg = match arg {
            Ok(a) => a,
            Err(line) => {
                self.pane.apply(PaneEvent::Info(line));
                for e in decidecard::DECIDE_EXAMPLES {
                    self.pane
                        .apply(PaneEvent::Muted(format!("e.g. /decide {e}")));
                }
                return;
            }
        };
        if self.decision.is_some() && self.offline() {
            self.clear_decision(setup::DECISION_OFFLINE.to_string(), true);
            return;
        }
        let Some(model) = self.routing.callable() else {
            let line = match self.pane.decision.clone() {
                Some(_) if let Some(status) = self.routing.unavailable() => {
                    govrun_govern::decide::unavailable_line(status)
                }
                Some(id) => format!(
                    "decision model {id} waits for /decide confirm · it is not asked about anything yet"
                ),
                None => DECIDE_NO_MODEL.to_string(),
            };
            self.pane.apply(PaneEvent::Info(line));
            return;
        };
        let ctx = self
            .decide_ctx
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default();
        let state = match &arg.state {
            slash::DecideState::Paste => {
                self.decide_paste = Some(arg);
                self.pane.apply(PaneEvent::Info(
                    "decide · paste the state now: the next paste is sent, not typed (the clipboard is not read)".to_string(),
                ));
                return;
            }
            slash::DecideState::Transcript => DecideInput::State(
                govrun_govern::decided::transcript_state(&ctx.transcript),
                false,
            ),
            slash::DecideState::Last => match ctx.last_result {
                Some(t) => {
                    let (s, cut) = govrun_govern::decided::capped_state(&t);
                    DecideInput::State(s, cut)
                }
                None => {
                    self.pane.apply(PaneEvent::Info(
                        "decide · no tool result yet for @last".to_string(),
                    ));
                    return;
                }
            },
            slash::DecideState::File(p) => match decide_file(&self.workspace, p) {
                Ok(path) => DecideInput::File(path),
                Err(line) => {
                    self.pane.apply(PaneEvent::Info(line));
                    return;
                }
            },
            slash::DecideState::Diff => DecideInput::Diff(self.workspace.clone()),
        };
        self.decide_run(model, arg, state);
    }

    /// `/decide` alone: the card that writes the question row by row. Its
    /// first row is the decision model; with none picked it says so, and
    /// Enter opens the decision list, then the key card when the key is
    /// not set, then the card again.
    fn decide_card_cmd(&mut self) {
        if self.decision.is_some() && self.offline() {
            self.clear_decision(setup::DECISION_OFFLINE.to_string(), true);
            return;
        }
        let Some(id) = self.pane.decision.clone() else {
            if self.offline() {
                self.pane
                    .apply(PaneEvent::Info(setup::DECISION_OFFLINE.to_string()));
                return;
            }
            // Row 1 says `decision model: none · Enter picks one`.
            self.pane.open_decide_card(decidecard::DecideCard::new(""));
            return;
        };
        if self.routing.callable().is_none() {
            // Unconfirmed or unavailable: the one-line form says which.
            self.decide_cmd(slash::parse_decide(Some("? | yes/no")));
            return;
        }
        self.pane.open_decide_card(decidecard::DecideCard::new(&id));
    }

    /// The `/decide` card set aside for its decision list, back with the
    /// decision slot as it is now.
    fn restore_decide_card(&mut self) {
        let Some(mut card) = self.pane.decide_held.take() else {
            return;
        };
        card.model = self.pane.decision.clone().unwrap_or_default();
        // A model picked: on to the question; none: row 1 again.
        card.cursor = if card.model.is_empty() {
            decidecard::MODEL_ROW
        } else {
            decidecard::QUESTION_ROW
        };
        card.error = None;
        card.blocked = self.decide_blocked();
        if card.blocked.is_some() {
            card.cursor = decidecard::MODEL_ROW;
        }
        self.pane.open_decide_card(card);
    }

    /// Why the decision model in the slot cannot be asked now: the task
    /// 103 unavailable line, or the wait for `/decide confirm`.
    fn decide_blocked(&self) -> Option<String> {
        let id = self.pane.decision.clone()?;
        if self.routing.callable().is_some() {
            return None;
        }
        Some(match self.routing.unavailable() {
            Some(status) => govrun_govern::decide::unavailable_line(status),
            None => format!("decision model {id} waits for /decide confirm"),
        })
    }

    /// After a decision model is picked: the `/decide` card when its
    /// `decision model` row asked for the pick, else the delegation card
    /// (full screen).
    fn after_decision_pick(&mut self) {
        if self.pane.decide_held.is_some() {
            self.restore_decide_card();
            // The delegation card is not opened over it: one notice says
            // what the model may do with asks, and how to change it.
            if self.full_ui() {
                self.pane.notice(format!(
                    "delegation: {} · /decide delegate changes it",
                    self.routing.effective_level().word()
                ));
            }
            return;
        }
        // What it may do with asks: the card, annotate until chosen.
        if self.full_ui() {
            self.open_delegation_card();
        }
    }

    /// The pasted text is the state of the `/decide … @paste` waiting.
    fn decide_with_paste(&mut self, text: &str) {
        let Some(arg) = self.decide_paste.take() else {
            return;
        };
        let Some(model) = self.routing.callable() else {
            self.pane
                .apply(PaneEvent::Info(DECIDE_NO_MODEL.to_string()));
            return;
        };
        let (s, cut) = govrun_govern::decided::capped_state(&text.replace('\r', "\n"));
        self.decide_run(model, arg, DecideInput::State(s, cut));
    }

    /// Sends one `/decide` question off the UI thread.
    fn decide_run(
        &mut self,
        model: Arc<dyn govrun_provider::DecisionModel>,
        arg: slash::DecideArg,
        input: DecideInput,
    ) {
        use govrun_govern::decided;
        let gate = self.gate.lock().map(|g| g.clone()).ok();
        let tx = self.events_tx.clone();
        let notes = self.notes.clone();
        let routing = self.routing.clone();
        let handle = self.runtime.handle().clone();
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            let (state, cut) = match input {
                DecideInput::State(s, cut) => (s, cut),
                // Read no more than the cap can keep (4 bytes a character
                // at most), never the whole of a large file.
                DecideInput::File(path) => match std::fs::File::open(&path).and_then(|f| {
                    use std::io::Read;
                    let mut b = Vec::new();
                    f.take(decided::STATE_BYTES_MAX).read_to_end(&mut b)?;
                    Ok(b)
                }) {
                    Ok(b) => decided::capped_state(&String::from_utf8_lossy(&b)),
                    Err(e) => {
                        let _ = tx.send(PaneEvent::Info(format!(
                            "decide · {}: {}",
                            pane::shown(&path.display().to_string()),
                            pane::shown(&e.to_string())
                        )));
                        let _ = tx.send(PaneEvent::Idle);
                        return;
                    }
                },
                DecideInput::Diff(ws) => match working_diff(&ws) {
                    Ok(d) if d.trim().is_empty() => {
                        let _ = tx.send(PaneEvent::Info(
                            "decide · the working tree has no changes for @diff".to_string(),
                        ));
                        let _ = tx.send(PaneEvent::Idle);
                        return;
                    }
                    Ok(d) => decided::capped_state(&d),
                    Err(e) => {
                        let _ = tx.send(PaneEvent::Info(format!("decide · @diff: {e}")));
                        let _ = tx.send(PaneEvent::Idle);
                        return;
                    }
                },
            };
            if cut {
                let _ = tx.send(PaneEvent::Info(format!("decide · {}", decided::cut_note())));
            }
            let levels = match &arg.form {
                decided::Form::Score(l) => l.len(),
                _ => 0,
            };
            let req = govrun_provider::DecisionRequest {
                model: model.model().to_string(),
                state,
                questions: vec![decided::question(
                    decided::QUESTION_ID,
                    &arg.question,
                    &arg.form,
                )],
            };
            match handle.block_on(model.decide(&req)) {
                Ok(resp) => {
                    if let Some(g) = &gate {
                        g.decision_asked(
                            model.audit_route(),
                            vec![decided::QUESTION_ID.to_string()],
                            &resp,
                            decided::USER_PURPOSE,
                        );
                    }
                    let line = decided::decided_line(&arg.question, &resp, levels);
                    // The model reads the same line at its next step.
                    notes.push(line.clone());
                    let _ = tx.send(PaneEvent::UserDecided(line));
                    let _ = tx.send(PaneEvent::Decision(pane::DecisionRow::from_parts(
                        decided::USER_PURPOSE,
                        &resp.audit_answers(),
                        resp.cost_usd.unwrap_or(0.0),
                        resp.latency_ms,
                    )));
                }
                // No answer: the line says why; the LLM is untouched.
                Err(e) => {
                    if let Some(line) = routing.failed(&e) {
                        let _ = tx.send(PaneEvent::Info(line));
                    }
                    let _ = tx.send(PaneEvent::UserDecided(decided::no_answer_line(
                        &arg.question,
                        &decided::reason(&e),
                    )));
                }
            }
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    /// `/decide test`: one fixed question (`is_ok`, a yes or no, "Answer
    /// yes." on the state "ok") to the decision model, off the UI thread;
    /// the typed answer, confidence, latency and cost, and the call's
    /// `Decision` audit row.
    fn decision_test(&mut self) {
        if self.offline() {
            self.clear_decision(setup::DECISION_OFFLINE.to_string(), true);
            return;
        }
        let Some(model) = self.decision.clone() else {
            self.pane.apply(PaneEvent::Info(
                "no decision model · /decide model <id> picks one".to_string(),
            ));
            return;
        };
        let gate = self.gate.lock().map(|g| g.clone()).ok();
        let cost = self.summary_cost.clone();
        let tx = self.events_tx.clone();
        let handle = self.runtime.handle().clone();
        let routing = self.routing.clone();
        self.awaiting += 1;
        self.runtime.spawn_blocking(move || {
            let req = govrun_provider::DecisionRequest {
                model: model.model().to_string(),
                state: govrun_provider::State::Text("ok".to_string()),
                questions: vec![govrun_provider::Question {
                    id: DECISION_TEST_QUESTION.to_string(),
                    kind: govrun_provider::QuestionKind::YesNo,
                    instructions: "Answer yes.".to_string(),
                }],
            };
            match handle.block_on(model.decide(&req)) {
                Ok(resp) => {
                    if let Some(g) = &gate {
                        g.decision_call(
                            model.audit_route(),
                            vec![DECISION_TEST_QUESTION.to_string()],
                            &resp,
                            DECISION_TEST_PURPOSE,
                        );
                    }
                    let row = pane::DecisionRow::from_parts(
                        DECISION_TEST_PURPOSE,
                        &resp.audit_answers(),
                        resp.cost_usd.unwrap_or(0.0),
                        resp.latency_ms,
                    );
                    let micro = row.cost_micro;
                    // A model that was unavailable is called again.
                    routing.set_available();
                    let _ = tx.send(PaneEvent::Info(decision_test_line(&resp)));
                    // The pane adds it at once; then the spend outside the
                    // agent's own calls holds it, so the loop's next totals
                    // (which replace the pane's) carry it once.
                    let _ = tx.send(PaneEvent::Decision(row));
                    cost.fetch_add(micro, Ordering::Relaxed);
                }
                Err(e) => {
                    if let Some(line) = routing.failed(&e) {
                        let _ = tx.send(PaneEvent::Info(line));
                    }
                    let _ = tx.send(PaneEvent::Info(format!(
                        "decision test · {} · failed: {}",
                        model.model(),
                        pane::shown(&e.to_string())
                    )));
                }
            }
            let _ = tx.send(PaneEvent::Idle);
        });
    }

    /// A model whose key (or AWS credentials) is not set, picked from the
    /// list or named with `/model <id>`: the pick is saved (provider and
    /// model, as a working pick from `/provider` saves them) and the "key
    /// needed" card opens. True when it did; false (nothing done) when the
    /// key is there, the model is local or unlisted, or this build does
    /// not run it.
    fn key_needed_card(&mut self, id: &str) -> bool {
        self.key_card_for(id, true)
    }

    /// [`Harness::key_needed_card`]; `explicit` for a pick the user made
    /// (a `key_command` that gave no key runs again), false when a run
    /// started for the pick has just finished.
    fn key_card_for(&mut self, id: &str, explicit: bool) -> bool {
        if !self.full_ui() {
            return false;
        }
        if self.key_run.is_some() {
            self.pane.apply(PaneEvent::Info(
                "key_command is still running · pick again after it".to_string(),
            ));
            return true;
        }
        // A pick while a key check runs is refused, never let through
        // unchecked.
        if self.key_check_run.is_some() {
            self.pane
                .apply(PaneEvent::Notice(KEY_CHECK_BUSY.to_string()));
            return true;
        }
        let choice = setup::Choice::load(&self.workspace);
        // The user's `key_command`, when the picked model's key is in
        // neither the environment nor the session store: run off the UI
        // thread, with a line saying so; the pick goes on when it ends.
        choice.register_key_commands();
        let plain = |k: &str| govrun_core::session_keys::env_var(k);
        if let Some(keycard::Need::Key { var }) = keycard::need(id, &choice, &plain) {
            if explicit {
                govrun_core::session_keys::retry(&var);
            }
            if govrun_core::session_keys::is_pending(&var) {
                self.pane.apply(PaneEvent::Notice(format!(
                    "running key_command for {var} {}",
                    govrun_tui::glyph("…", "...")
                )));
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = govrun_core::session_keys::resolve(&var);
                    let _ = tx.send(());
                });
                self.key_run = Some((id.to_string(), rx));
                self.awaiting += 1;
                return true;
            }
        }
        let env = |k: &str| govrun_core::session_keys::env_var(k);
        let places = self.decision_places();
        let shell = keycard::Shell::detect(&|k: &str| std::env::var(k).ok());
        let Some((card, saved)) = keycard::for_pick(&places, &choice, id, &env, shell) else {
            // Credentials are there: a Bedrock pick asks whether the
            // account has the model enabled first.
            if access::checks(id) {
                if self.access_run.is_some() {
                    self.pane.apply(PaneEvent::Info(
                        "model access check is still running · pick again after it".to_string(),
                    ));
                } else {
                    self.start_access_check(id, true);
                }
                return true;
            }
            // The key is there: checked with the vendor first when it
            // has not been this session (a new provider, a new key); the
            // switch follows an answer that lets it through.
            let info = govrun_provider::Catalog::for_user()
                .get(id)
                .cloned()
                .or_else(|| self.key_start.clone().filter(|m| m.id == id));
            return info.is_some_and(|m| self.start_key_check(&m, true));
        };
        if let Err(e) = saved {
            self.pane.apply(PaneEvent::Info(format!("not saved: {e}")));
        }
        self.pane.open_key_card(card);
        true
    }

    /// The card kept a pasted key: into this process's session store
    /// (memory only, never the environment, a file or the transcript),
    /// one line saying so, then the switch to `model`.
    fn keep_session_key(
        &mut self,
        var: &str,
        model: &str,
        key: &govrun_core::session_keys::SecretText,
    ) {
        // A paste replacing an exported key the vendor rejected wins
        // over it for this process (the environment is never changed).
        let exported = std::env::var(var).is_ok_and(|v| !v.trim().is_empty());
        let kept = if exported {
            govrun_core::session_keys::set_over_env(var, key)
        } else {
            govrun_core::session_keys::set(var, key)
        };
        if kept {
            self.pane
                .apply(PaneEvent::Notice(keycard::key_set_line(var)));
            match choices::decision_of_key(model) {
                // The pick is saved now that its key is there.
                Some(id) => {
                    let choice = self.decision_choice();
                    let set = self.set_decision(id, &choice, true);
                    let line = match &set {
                        Ok(()) => {
                            let mut line = format!(
                                "decision model {id} · answers beside {} · the LLM stays",
                                self.pane.totals.model
                            );
                            let places = self.decision_places();
                            if let Err(e) = setup::save_decision(&places, Some(id), false) {
                                line.push_str(&format!(" · not saved: {e}"));
                            }
                            line
                        }
                        Err(l) => l.clone(),
                    };
                    self.pane.apply(PaneEvent::Info(line));
                    if set.is_ok() {
                        self.after_decision_pick();
                    }
                }
                None => {
                    let _ = self.slash(&format!("/model {model}"));
                }
            }
        } else {
            // The card only offers a paste for a `*_KEY` name, so a
            // refusal here is a value too short to be a key.
            self.pane.apply(PaneEvent::Info(format!(
                "{var} not kept · a key is at least {} characters",
                govrun_core::session_keys::MIN_REDACT_LEN
            )));
        }
    }

    /// Acts on a list pick the pane hands over.
    fn list_pick(&mut self, kind: list::ListKind, key: &str) {
        use list::ListKind;
        let info = |h: &mut Harness, s: String| h.pane.apply(PaneEvent::Info(s));
        match kind {
            ListKind::Model { .. } if choices::decision_of_key(key).is_some() => {
                // The decision family: the decision slot only, never the LLM.
                let id = choices::decision_of_key(key)
                    .unwrap_or_default()
                    .to_string();
                // Saved to the user's config even from a save list: a
                // repository's policy is never written with a decision model.
                self.pick_decision(&id);
            }
            ListKind::Model { save } => {
                if save {
                    let provider = setup::Provider::of_model(key);
                    let places = self.decision_places();
                    match setup::save_choice(&places, provider, key, "") {
                        Ok(()) => info(
                            self,
                            format!("provider · {} · model · {key}", provider.label()),
                        ),
                        Err(e) => info(self, format!("not saved: {e}")),
                    }
                }
                let _ = self.slash(&format!("/model {key}"));
            }
            ListKind::PricesApply => self.prices_apply(key),
            ListKind::Resume => {
                if let Some(why) = resume_refusal(self.pane.running, self.members_live()) {
                    info(self, why.to_string());
                    return;
                }
                let found = session::list(&self.workspace)
                    .into_iter()
                    .find(|s| s.id == key);
                match found {
                    Some(s) => {
                        if self.cmds.send(Cmd::Resume(s.path)).is_ok() {
                            self.awaiting += 1;
                        }
                    }
                    None => info(self, format!("session {key} is gone")),
                }
            }
            ListKind::Compact => {
                let cmd = if key == "apply" {
                    Cmd::Compact
                } else {
                    Cmd::CompactDry
                };
                if self.pane.running {
                    info(self, "a turn is running · compact after it".to_string());
                } else if self.cmds.send(cmd).is_ok() {
                    self.pane.compact_asked = true;
                    self.awaiting += 1;
                }
            }
            ListKind::CompactPct => {
                let _ = self.slash(&format!("/compact auto {key}"));
            }
            ListKind::Audit => {
                let events = self.audit.read_task(self.task_id).unwrap_or_default();
                let line = key
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| events.get(i))
                    .and_then(|e| serde_json::to_string(&e.kind).ok())
                    .map(|j| govrun_tui::sanitize(&j))
                    .unwrap_or_else(|| "audit: that event is gone".to_string());
                info(self, line);
            }
            _ => {}
        }
    }

    /// Ends the session within ten seconds (see [`Harness::finish_within`]).
    pub fn finish(self, how: Finish) -> Vec<Event> {
        self.finish_within(how, Duration::from_secs(10))
    }

    /// Ends the session: cancels a running turn and stops the loop. When
    /// standalone it records `TaskFinished` (`failed`, straight to the
    /// sink, when the loop does not stop within `limit`). Returns the
    /// task's events.
    pub fn finish_within(self, how: Finish, limit: Duration) -> Vec<Event> {
        let (events, lines) = self.finish_quiet(how, limit);
        // `gc-on-exit: true`: the drift list, after the pane is gone.
        // The terminal may be gone (its window closed while another
        // screen kept the session): a failed write is not a panic.
        let mut out = std::io::stdout();
        for l in lines {
            let _ = writeln!(out, "{l}");
        }
        events
    }

    /// [`Harness::finish_within`] without printing: the task's events and
    /// the `gc-on-exit` lines ([`govrun_agent::Agent::gc_on_exit_lines`]).
    pub fn finish_quiet(self, how: Finish, limit: Duration) -> (Vec<Event>, Vec<String>) {
        let (events, lines, _) = self.finish_with_receipt(how, limit);
        (events, lines)
    }

    /// [`Harness::finish_quiet`], and the session's receipt, written to
    /// `.govrun/sessions/<id>.receipt.md` (none when no agent ran).
    pub fn finish_with_receipt(
        mut self,
        how: Finish,
        limit: Duration,
    ) -> (Vec<Event>, Vec<String>, Option<receipt::Receipt>) {
        self.goal_at_exit();
        self.schedule_at_exit();
        self.learning_re_edited();
        // Every job ends before the receipt is read: none outlives GovRun.
        stop_jobs(&self.jobs, self.gate_now().as_deref(), "session end");
        self.cancel();
        let _ = self.cmds.send(Cmd::Quit);
        let agent = self.worker.take().and_then(|w| {
            self.runtime
                .block_on(async { tokio::time::timeout(limit, w).await.ok()?.ok() })
        });
        self.pump();
        let exit_lines = gc::exit_lines(agent.as_ref());
        if self.standalone || self.adopted {
            match &agent {
                Some(agent) => {
                    let events = self.audit.read_task(self.task_id).unwrap_or_default();
                    let (files, flags) = counts(&events);
                    let cost = agent.session_cost() + self.summary_cost.load(Ordering::Relaxed);
                    // The total shown against the audit's rows, children
                    // included: a difference is a warning row, never a
                    // different figure.
                    let shown = cost.saturating_add(agent.session_spend().children);
                    let audit = &self.audit;
                    let read = |id: Uuid| audit.read_task(id).unwrap_or_default();
                    if let Some(what) = spend_check(shown, &events, &read) {
                        agent.gate().spend_mismatch(&what);
                    }
                    // This task's own row: each subagent's spend is on its
                    // own task's row, so no sum over the rows counts it twice.
                    agent.gate().task_finished(
                        how.reason(),
                        govrun_agent::usd_from_micros(cost),
                        files,
                        flags,
                    );
                }
                None => record_failed(self.sink.as_ref(), self.task_id, None),
            }
        }
        // The session goes into `.govrun/precedents.jsonl` after its
        // `TaskFinished` (hosted: the launcher records that; the outcome
        // then comes from the session's last stop).
        let mut exit_lines = exit_lines;
        if let Some(agent) = &agent {
            let events = self.audit.read_task(self.task_id).unwrap_or_default();
            // A failure is said once on the way out, never silent.
            if let Err(why) = index_precedent(agent.workspace(), agent.session(), &events) {
                exit_lines.push(format!("precedent · not indexed: {why}"));
            }
        }
        let session = agent.as_ref().and_then(|a| {
            a.session()
                .path()
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        });
        drop(agent);
        let budget = self.receipt_budget();
        let queue_rows = self.queue.receipt_rows();
        let receipt = session.map(|id| {
            let mut r = receipt::load(&receipt::Source {
                workspace: &self.workspace,
                audit: &self.audit,
                task: self.task_id,
                session: &id,
                state: Some(how.reason().as_str()),
                budget,
            });
            r.set_queue(&queue_rows);
            if let Err(e) = r.write(&self.workspace) {
                exit_lines.push(format!("receipt · not written: {e}"));
            }
            r
        });
        let Harness {
            runtime,
            audit,
            task_id,
            ..
        } = self;
        // A loop stuck in a blocking call must not hold the exit.
        runtime.shutdown_background();
        (
            audit.read_task(task_id).unwrap_or_default(),
            exit_lines,
            receipt,
        )
    }
}

/// `/audit`'s lines: the task's audit file, then its last `n` events.
pub fn audit_lines(audit: &LocalAudit, task_id: Uuid, n: usize) -> Vec<String> {
    let mut out = vec![format!("audit {}", audit.task_file(task_id).display())];
    let events = audit.read_task(task_id).unwrap_or_default();
    if events.is_empty() {
        out.push("no events recorded yet".to_string());
    }
    let from = events.len().saturating_sub(n);
    out.extend(events[from..].iter().map(audit_event_line));
    out
}

/// `/behaviour`'s lines: a header, then `test-tamper · ask · 2 today ·
/// <what it catches>` per rule (the setting's source when not the
/// default). Counts are the `behaviour:<id>` rows of `events` on `today`
/// (local time).
pub fn behaviour_lines(
    settings: &govrun_govern::behaviour::Settings,
    events: &[Event],
    today: chrono::NaiveDate,
) -> Vec<String> {
    use govrun_govern::behaviour::{FLAG_PREFIX, Rule};
    let mut counts = std::collections::HashMap::new();
    for e in events {
        if let govrun_core::EventKind::Flag { rule, .. } = &e.kind
            && let Some(id) = rule.strip_prefix(FLAG_PREFIX)
            && e.at.with_timezone(&chrono::Local).date_naive() == today
        {
            *counts.entry(id.to_string()).or_insert(0u32) += 1;
        }
    }
    let total: u32 = counts.values().sum();
    let mut out = vec![format!(
        "behaviour rules · {total} triggered today · [behaviour] <id> = \"off\" | \"note\" | \"ask\" | \"block\" | \"stop\" in your config"
    )];
    for r in Rule::ALL {
        let n = counts.get(r.id()).copied().unwrap_or(0);
        let src = match settings.source(r) {
            "default" => String::new(),
            s => format!(" ({s})"),
        };
        out.push(format!(
            "{} · {}{src} · {n} today · {}",
            r.id(),
            settings.response(r).word(),
            r.what()
        ));
    }
    out
}

/// One audit event as `12:04:31 tool_call · bash`.
pub fn audit_event_line(e: &Event) -> String {
    let v = serde_json::to_value(&e.kind).unwrap_or_default();
    let field = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let mut line = format!(
        "{} {}",
        e.at.format("%H:%M:%S"),
        field("type").unwrap_or_else(|| "event".to_string())
    );
    for k in ["tool", "verdict", "model", "rule"] {
        if let Some(x) = field(k) {
            line.push_str(&format!(" · {}", govrun_tui::sanitize(&x)));
        }
    }
    line
}

fn counts(events: &[Event]) -> (u32, u32) {
    let mut files = std::collections::HashSet::new();
    let mut flags = 0u32;
    for e in events {
        match &e.kind {
            EventKind::ChangeSet { files: f } => {
                for c in f {
                    files.insert(c.path.clone());
                }
            }
            // The auto-approve row is a setting, not a flag.
            EventKind::Flag { rule, .. } if rule == govrun_govern::AUTO_APPROVE_RULE => {}
            EventKind::Flag { .. } => flags += 1,
            _ => {}
        }
    }
    (files.len() as u32, flags)
}

/// One scripted step for [`run_child_with`].
#[derive(Debug, Clone)]
pub enum Step {
    /// Typed input: a message, or a slash command.
    Input(String),
    /// Answer the pending ask.
    Answer(bool),
    /// A double Ctrl-C.
    Interrupt,
    /// An event applied as if the loop had sent it (tests).
    Event(Box<PaneEvent>),
    /// A key pressed in the pane (a list's `x`, say).
    Key(crossterm::event::KeyEvent),
}

/// What a scripted run left behind.
pub struct Outcome {
    pub pane: PaneState,
    pub finish: Finish,
    pub events: Vec<Event>,
    /// What the session printed on exit (`gc-on-exit: true`).
    pub exit_lines: Vec<String>,
    /// The receipt written on quit.
    pub receipt: Option<receipt::Receipt>,
}

/// Runs the harness without a terminal: each step is applied, and the
/// run settles (no turn running, or an ask pending) before the next. The
/// end of the script is the end of input (`completed`).
pub fn run_child_with(setup: Setup, script: Vec<Step>) -> Result<Outcome, String> {
    let prompt = setup.args.prompt.clone().filter(|p| !p.trim().is_empty());
    let mut h = prepare(setup)?;
    h.scripted = true;
    let limit = Duration::from_secs(20);
    if let Some(p) = prompt {
        h.submit(&p);
        h.settle(limit);
    }
    let mut finish = Finish::Completed;
    for step in script {
        match step {
            Step::Input(t) => {
                let action = if t.starts_with('/') {
                    PaneAction::Slash(t)
                } else if let Some(c) = govrun_agent::user_run::run_command(&t) {
                    PaneAction::Run(c.to_string())
                } else {
                    PaneAction::Submit(t)
                };
                if let Some(f) = h.act(action) {
                    finish = f;
                    break;
                }
            }
            Step::Answer(allow) => {
                if let Some(a) = h.pane.ask.clone() {
                    h.answer(&a.ask_id, allow);
                }
            }
            Step::Interrupt => {
                finish = Finish::Interrupted;
                break;
            }
            Step::Event(e) => h.pane.apply(*e),
            Step::Key(k) => {
                let action = h.pane.on_key(k);
                if let Some(f) = h.act(action) {
                    finish = f;
                    break;
                }
            }
        }
        h.settle(limit);
    }
    if h.pane.fatal.is_some() {
        finish = Finish::Failed;
    }
    let pane_snapshot = h.pane.clone();
    let (events, exit_lines, receipt) = h.finish_with_receipt(finish, Duration::from_secs(10));
    Ok(Outcome {
        pane: pane_snapshot,
        finish,
        events,
        exit_lines,
        receipt,
    })
}

// ---- the unattended queue -------------------------------------------

/// What `govrun run --queue` left behind.
pub struct QueueOutcome {
    /// The receipt's lines, its `queue` section included (for stdout).
    pub lines: Vec<String>,
    /// Every task ended `done`.
    pub all_done: bool,
    pub queue: queue::Queue,
    pub events: Vec<Event>,
    pub receipt: Option<receipt::Receipt>,
}

/// The line when an ask comes up and nobody is here to answer it.
pub fn unanswered_ask_line(subject: &str) -> String {
    unattended_ask_line(subject, "nobody to answer")
}

/// The line when an unattended run denies an ask: `ask · <subject> ·
/// denied: <why>`.
pub fn unattended_ask_line(subject: &str, why: &str) -> String {
    format!("ask · {} · denied: {why}", govrun_tui::sanitize(subject))
}

/// Runs `tasks` headless, one after the other in one session, each as
/// its own turn under the session's gate, budget and limit wait, then
/// writes the receipt with the queue's rows. Queue lines, waiting lines
/// and denied asks go to `progress`. An ask is denied (nobody is here to
/// answer it) and the turn goes on.
pub fn run_queue(
    setup: Setup,
    tasks: Vec<String>,
    progress: &dyn Fn(&str),
) -> Result<QueueOutcome, String> {
    let mut h = prepare(setup)?;
    h.set_unattended(true);
    // The audit says whether the app answered when the run began, as the
    // link's later switches are audited.
    if let Some(gate) = h.gate_now() {
        let state = if h.pane.info.connected {
            "connected"
        } else {
            "not found"
        };
        gate.record_app_link(state, &h.link.status().address);
    }
    // The start's flag lines (a model the repository proposes, policy
    // warnings): an unattended run says them instead of silently running
    // the user's own model.
    for item in &h.pane.items {
        if let pane::Item::Note(govrun_agent::NoteKind::Flag, l) = item {
            progress(l);
        }
    }
    let mut seen = h.pane.items.len();
    let mut notices_seen = h.pane.notices_said;
    for t in &tasks {
        if let Err(e) = h.queue_add_goal(t) {
            progress(&e);
        }
    }
    h.queue_start();
    let mut remote_waits: std::collections::HashMap<String, std::time::Instant> =
        std::collections::HashMap::new();
    loop {
        h.settle(Duration::from_millis(500));
        for item in h.pane.items.iter().skip(seen) {
            match item {
                pane::Item::Info(l)
                    if l.starts_with("queue")
                        || l.starts_with("remote · ")
                        || l.ends_with(remote::FROM_PHONE) =>
                {
                    progress(l)
                }
                pane::Item::Note(
                    govrun_agent::NoteKind::Budget
                    | govrun_agent::NoteKind::Error
                    | govrun_agent::NoteKind::Flag,
                    l,
                ) => progress(l),
                _ => {}
            }
        }
        seen = h.pane.items.len();
        // The queue's status and a limit wait are notices: the
        // headless run prints them as before.
        let fresh = h.pane.notices_said - notices_seen;
        let skip = h.pane.notices.len().saturating_sub(fresh);
        for n in h.pane.notices.iter().skip(skip) {
            if n.text.starts_with("queue")
                || n.text.starts_with("goal")
                || n.text.starts_with("waiting for the limit")
                || n.text.starts_with("idle limit")
            {
                progress(&n.text);
            }
        }
        notices_seen = h.pane.notices_said;
        if let Some(a) = h.pane.ask.clone() {
            // Posted to the phone: wait up to `[remote] wait_secs` for its
            // answer, then deny.
            if h.remote_waits_on(&a.ask_id) {
                let wait = h.remote_wait();
                let started = *remote_waits.entry(a.ask_id.clone()).or_insert_with(|| {
                    progress(&format!(
                        "ask · {} · waiting up to {}s for an answer from your phone",
                        govrun_tui::sanitize(&a.subject),
                        wait.as_secs()
                    ));
                    std::time::Instant::now()
                });
                if started.elapsed() < wait {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                let why = format!("no answer within {}s", wait.as_secs());
                progress(&unattended_ask_line(&a.subject, &why));
                h.deny_unattended_because(&a.ask_id, &a.subject, &why);
                continue;
            }
            progress(&unanswered_ask_line(&a.subject));
            h.deny_unattended(&a.ask_id, &a.subject);
            continue;
        }
        let idle = !h.pane.running && h.awaiting == 0;
        if h.pane.fatal.is_some() || (idle && h.queue.current.is_none() && !h.queue.running) {
            break;
        }
    }
    let finish = if h.pane.fatal.is_some() {
        Finish::Failed
    } else {
        Finish::Completed
    };
    let queue = h.queue.clone();
    let (events, _, receipt) = h.finish_with_receipt(finish, Duration::from_secs(10));
    let lines = receipt
        .as_ref()
        .map(|r| r.plain(receipt::WIDTH))
        .unwrap_or_default();
    let all_done =
        finish == Finish::Completed && queue.tasks.iter().all(|t| t.state == queue::State::Done);
    Ok(QueueOutcome {
        lines,
        all_done,
        queue,
        events,
        receipt,
    })
}

// ---- the terminal ----------------------------------------------------

/// Runs the harness on the terminal: in the launcher's PTY (`child`) or
/// full screen (standalone). Returns the exit code.
pub fn run_terminal(mut setup: Setup) -> i32 {
    let standalone = setup.standalone;
    if standalone {
        match choose_model(&setup) {
            Ok(Ok((model, card_ran))) => {
                // A `key_command` is not used for Amazon Bedrock: said once,
                // muted, under the welcome.
                if setup.opening_note.is_none()
                    && setup::Provider::of_model(&model) == setup::Provider::Bedrock
                    && setup::Choice::load(&setup.args.cwd)
                        .key_command_notes()
                        .iter()
                        .any(|n| n == setup::KEY_COMMAND_BEDROCK)
                {
                    setup.opening_note = Some(setup::KEY_COMMAND_BEDROCK.to_string());
                }
                setup.args.model = Some(model);
                if card_ran {
                    setup.providers = wiring::factory_for(&setup.args.cwd);
                    // A key pasted on the setup card's "key needed" card:
                    // said once under the welcome (its name, never its value).
                    if let Some((var, _)) = govrun_core::session_keys::pairs().first()
                        && setup.opening_note.is_none()
                    {
                        setup.opening_note = Some(keycard::key_set_line(var));
                    }
                }
            }
            // Left the card: nothing was recorded, so no agent line and no
            // audit path (Esc 0, Ctrl-C twice 130).
            Ok(Err(left)) => return left.exit_code(),
            Err(e) => {
                eprintln!("govrun: terminal: {e}");
                return Finish::Failed.exit_code();
            }
        }
    }
    let prompt = setup.args.prompt.clone().filter(|p| !p.trim().is_empty());
    let audit = setup.audit.clone();
    // Fixed here so a failed start can name the task on its exit line.
    let task = *setup.args.task.get_or_insert_with(Uuid::new_v4);
    let name = govrun_core::given_agent_name(setup.args.name.as_deref()).unwrap_or_else(|| {
        govrun_core::default_agent_name(
            setup.args.prompt.as_deref(),
            &setup.args.cwd.display().to_string(),
        )
    });
    let enforced = setup.args.enforce;
    let mut h = match prepare(setup) {
        Ok(h) => h,
        Err(e) if standalone => {
            // Alone (below the full view's floor too): the exit line with
            // the reason, and the audit path when the start was recorded.
            println!(
                "{}",
                failed_start_line(&name, &task.to_string(), enforced, &e)
            );
            let path = audit.task_file(task);
            if path.exists() {
                println!("{}", govrun_core::audit_line(&path));
            }
            return Finish::Failed.exit_code();
        }
        Err(e) => {
            eprintln!("govrun harness: {e}");
            return Finish::Failed.exit_code();
        }
    };
    let task_id = h.task_id;
    // A session that starts on a Bedrock model checks its access once.
    h.check_start_access();
    // The start model's key is checked before the first message goes.
    h.check_start_key();
    let finish = match drive(&mut h, prompt) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "govrun harness: terminal: {e}");
            Finish::Failed
        }
    };
    // The exit line reads as the status line did: the same spend and the
    // same count by mode.
    let line = exit_line(&h.pane, &h.name, &task_id.to_string(), finish);
    let grown = h.grown.take();
    let session_socket = h.screens.take();
    let watch = h.end_watch.take();
    let signalled = h.signalled;
    let tty_gone = h.tty_gone;
    let limit = if signalled {
        lifecycle::WORKER_LIMIT
    } else {
        Duration::from_secs(10)
    };
    let (_events, gc_lines, receipt) = h.finish_with_receipt(finish, limit);
    if signalled {
        // Nothing the session started outlives it: team children and MCP
        // servers still running are stopped, and the lock file goes now
        // (the process ends next).
        govrun_core::children::end_all(Duration::from_millis(300));
        govrun_agent::session::release_held_locks();
    }
    // Grown into the launcher: the socket goes, so the session's tile
    // ends, and the launcher closes (or stays with the other agents it
    // runs) before anything is printed under it. The watch forgets it
    // first: a forced end never touches the path after this.
    if let Some(w) = &watch {
        w.set_socket(None);
    }
    drop(session_socket);
    if let Some(mut g) = grown {
        g.wait();
    }
    // `gc-on-exit: true`: the drift list. The terminal may be gone (its
    // window closed while another screen kept the session): a failed
    // write is not a panic, and a hung-up one is not written at all.
    if !tty_gone {
        let mut out = std::io::stdout();
        for l in gc_lines {
            let _ = writeln!(out, "{l}");
        }
    }
    if standalone && !tty_gone {
        let path = audit.task_file(task_id);
        let mut signed = [line];
        govrun_core::sign_off(govrun_tui::EXIT_BRAND, &mut signed);
        let [line] = signed;
        let mut out = std::io::stdout();
        // The receipt first: whole when the terminal has the rows for it,
        // else its title and how to read it.
        if let Some(r) = &receipt {
            let rows = crossterm::terminal::size().ok().map(|(_, r)| r);
            for l in r.quit_lines(rows) {
                let _ = writeln!(out, "{l}");
            }
            let _ = writeln!(out);
        }
        let _ = writeln!(out, "{line}");
        let _ = writeln!(out, "{}", govrun_core::audit_line(&path));
    }
    if let Some(w) = watch {
        w.finished();
    }
    finish.exit_code()
}

/// The exit line of a start that failed: `agent repo (1a2b3c4d) · failed ·
/// 0 recorded · <reason>`, the reason as [`failure_error`] words it.
pub fn failed_start_line(name: &str, task: &str, enforced: bool, error: &str) -> String {
    let mut line = govrun_core::exit_line(
        name,
        task,
        FinishReason::Failed.as_str(),
        &pane::count_text(enforced, 0, 0),
        None,
    );
    if let Some(why) = failure_error(error) {
        line.push_str(" · ");
        line.push_str(&why);
    }
    line
}

/// `/launcher`: opens `govrun launch` for `workspace` in a new terminal
/// window, and says so, or names the command to paste.
pub fn launcher_line(windows: &govrun_engines::window::Spawner, workspace: &Path) -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "govrun".to_string());
    let cmd = vec![exe, "launch".to_string()];
    match windows.open(&cmd, workspace) {
        Ok(o) => format!("launcher opened in a new {} window", o.via()),
        Err(_) => "no terminal window could be opened · run in another terminal: govrun launch"
            .to_string(),
    }
}

/// The line printed on exit, through [`govrun_core::exit_line`]: `agent
/// repo (1a2b3c4d) · completed · 1 recorded · $0.0012` (enforced: `1
/// checked · 0 blocked`), with the status line's count and spend.
pub fn exit_line(pane: &PaneState, name: &str, task: &str, finish: Finish) -> String {
    let unknown = pane.usage_missing > 0;
    govrun_core::exit_line_costed(
        name,
        task,
        finish.reason().as_str(),
        &pane::calls_text(pane),
        pane.totals.priced.then(|| pane.spend_micro_usd()),
        unknown,
    )
}

/// The model to run: a usable one straight away, or the setup card's
/// choice (`true` when the card ran). `Err` with how the card was left.
fn choose_model(setup: &Setup) -> std::io::Result<Result<(String, bool), Finish>> {
    let ws = &setup.args.cwd;
    let mut choice = setup::Choice::load(ws);
    // `--resume` starts on the session's own model and provider, from its
    // log, not the saved choice (an explicit `--model` still wins).
    let resuming = setup
        .args
        .resume
        .as_deref()
        .and_then(|id| resume_start(ws, id));
    let cli = setup.args.model.as_deref().filter(|m| !m.trim().is_empty());
    if let Some((_, model, provider)) = resuming.as_ref().filter(|_| cli.is_none()) {
        choice = setup::resume_choice(&choice, model, provider.as_deref());
    }
    // The model to start needs its key now: the user's `key_command` runs
    // (once) for it when the environment does not have it.
    choice.register_key_commands();
    let resolve = |k: &str| govrun_core::session_keys::resolve(k);
    let quick = setup::Env {
        var: &resolve,
        ollama: false,
    };
    if let Some(m) = setup::usable_model(cli, &choice, &quick) {
        return Ok(Ok((m, false)));
    }
    // The card reads every provider's variable: no command runs for that.
    let var = |k: &str| govrun_core::session_keys::env_var(k);
    let env = setup::Env {
        var: &var,
        ollama: setup::ollama_reachable(),
    };
    if let Some(m) = setup::usable_model(cli, &choice, &env) {
        return Ok(Ok((m, false)));
    }
    // A `key_command` that gave no key says so on the card (its exit code,
    // never its output).
    for (var, _) in choice.key_commands_by_var() {
        if let Some(why) = govrun_core::session_keys::command_error(&var) {
            choice.warnings.push(format!("{var}: {why}"));
        }
    }
    let mut card = setup::SetupCard::new(&choice, &env);
    // The resume is kept: whatever the card picks, the same log resumes.
    if let Some((id, model, _)) = resuming.as_ref().filter(|_| cli.is_none()) {
        card.resuming = Some(resume_card_line(id, model, &choice));
    }
    // A decision model alone never runs: the LLM slot generates the work.
    if let Some(line) = setup::decision_without_llm(setup.args.model.as_deref(), &choice, &env) {
        card.error.get_or_insert(line.to_string());
    }
    Ok(run_setup_card(setup, card)?.map(|m| (m, true)))
}

/// `--resume <id>`: the session's full id and its log's last model line
/// (model, provider). `None` when no single session matches or its log
/// has no model line; `prepare` then says why.
pub fn resume_start(ws: &Path, id: &str) -> Option<(String, String, Option<String>)> {
    let info = session::find(ws, id).ok()?;
    let lines = govrun_agent::SessionLog::read(&info.path).ok()?;
    let (model, provider) = govrun_agent::session::last_start(&lines)?;
    Some((info.id, model, provider))
}

/// The setup card's title line for a resume whose model cannot run:
/// `resuming 5b9bc2bf · claude-opus-5-5 needs ANTHROPIC_API_KEY`.
pub fn resume_card_line(id: &str, model: &str, choice: &setup::Choice) -> String {
    format!(
        "resuming {} · {model} needs {}",
        session::short_id(id),
        setup::resume_needs(choice)
    )
}

/// The setup card on its own screen until a model can run or the user
/// leaves: `Err(Completed)` for Esc or a save without its key (the saved
/// line printed), `Err(Interrupted)` for Ctrl-C twice.
fn run_setup_card(
    setup: &Setup,
    mut card: setup::SetupCard,
) -> std::io::Result<Result<String, Finish>> {
    use crossterm::event::{self, Event as TermEvent};
    use crossterm::terminal;
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;

    terminal::enable_raw_mode()?;
    // `TERM=dumb`: no alternate screen (and no mouse on the card).
    let caps = govrun_tui::term_caps();
    let plan = term::ScreenPlan {
        mouse: false,
        ..term::screen_plan(caps, true, false)
    };
    if let Err(e) = term::enter_screen(&mut std::io::stdout(), plan) {
        let _ = terminal::disable_raw_mode();
        return Err(e);
    }
    term::install_panic_hook();
    term::set_active(true);
    let view = full::SetupView {
        version: setup.version.clone(),
        color: setup.color,
        mode: if setup.color {
            govrun_mascot::auto_mode()
        } else {
            govrun_mascot::ColorMode::None
        },
        mascot: setup.mascot,
        connected: matches!(setup.connection, govrun_app::Connection::Connected(_)),
        app_installed: govrun_app::runtime_file_state() == govrun_app::RuntimeFile::Trusted,
        app_configured: app_configured(),
        tick: 0,
        reduced_motion: govrun_mascot::reduced_motion(),
        colors16: setup.color && govrun_tui::sixteen_colors(&|k| std::env::var(k).ok()),
        caps: Some(govrun_tui::term_caps()),
        // The card records nothing, so the tile's variable alone decides:
        // the view opens it standalone (no `--child`) and still hosts it.
        hosted: hosted_env(&|k| std::env::var(k).ok()),
    };
    let mut view = view;
    let animate = setup.animate && !view.reduced_motion;
    let opened = std::time::Instant::now();
    let places = setup::Places::of(&setup.args.cwd);
    // `Ok(model)` runs it; `Err((how, line))` leaves, printing the line
    // if any.
    let result = (|| -> std::io::Result<Result<String, (Finish, Option<String>)>> {
        let mut term = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
        let var = |k: &str| std::env::var(k).ok();
        let mut frame = 0;
        // The "key needed" card after a save without its key, with the
        // saved line to print if the card is left.
        let mut key: Option<(keycard::KeyCard, String)> = None;
        loop {
            // The welcome face rests and blinks once every six seconds.
            if animate {
                let tick = govrun_tui::MascotMode::Animate.tick(opened.elapsed());
                let key = full::header_face_frame(tick);
                if key != frame {
                    frame = key;
                    view.tick = tick;
                }
            }
            match &key {
                Some((kc, _)) => {
                    term.draw(|f| full::render_setup_key_card(f, f.area(), &card, kc, &view))?
                }
                None => term.draw(|f| full::render_setup(f, f.area(), &card, &view))?,
            };
            if !event::poll(TICK)? {
                continue;
            }
            let ev = event::read()?;
            if let (Some((kc, _)), TermEvent::Paste(s)) = (key.as_mut(), &ev) {
                kc.paste(s);
                continue;
            }
            let TermEvent::Key(k) = ev else {
                continue;
            };
            // Only a press probes (Windows also reports the release).
            if k.kind != crossterm::event::KeyEventKind::Press {
                continue;
            }
            // The card's keys: a kept key runs the saved model for this
            // session; Esc, Ctrl-D or Ctrl-C leave as the save did.
            if let Some((kc, line)) = key.as_mut() {
                let ctrl = k
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL);
                if ctrl && matches!(k.code, crossterm::event::KeyCode::Char('d' | 'c')) {
                    return Ok(Err((Finish::Completed, Some(line.clone()))));
                }
                match kc.on_key(k) {
                    keycard::CardKey::Stay => {}
                    keycard::CardKey::Close => {
                        return Ok(Err((Finish::Completed, Some(line.clone()))));
                    }
                    keycard::CardKey::Keep(secret) => {
                        let var = kc.var().unwrap_or_default().to_string();
                        if govrun_core::session_keys::set(&var, &secret) {
                            return Ok(Ok(kc.model.clone()));
                        }
                    }
                }
                continue;
            }
            let probe = matches!(k.code, crossterm::event::KeyCode::Char('r'))
                || card.provider == setup::Provider::Ollama;
            let env = setup::Env {
                var: &var,
                ollama: probe && setup::ollama_reachable(),
            };
            match setup::step(&mut card, k, &places, &env) {
                setup::Outcome::Stay => {}
                setup::Outcome::Run(model) => return Ok(Ok(model)),
                setup::Outcome::Quit => return Ok(Err((Finish::Completed, None))),
                setup::Outcome::Interrupted => return Ok(Err((Finish::Interrupted, None))),
                // Saved without its key: the "key needed" card, the same
                // two ways out as after a pick in the session.
                setup::Outcome::Saved(line)
                    if card.provider != setup::Provider::Ollama
                        && govrun_core::session_keys::valid_name(&card.key_env) =>
                {
                    let need = keycard::Need::Key {
                        var: card.key_env.clone(),
                    };
                    let shell = keycard::Shell::detect(&var);
                    key = Some((keycard::KeyCard::new(need, &card.model_id(), shell), line));
                }
                setup::Outcome::Saved(line) => {
                    // One frame with the saved line on the card.
                    term.draw(|f| full::render_setup(f, f.area(), &card, &view))?;
                    return Ok(Err((Finish::Completed, Some(line))));
                }
            }
        }
    })();
    term::restore();
    match result? {
        Ok(model) => Ok(Ok(model)),
        // Saved without its key: the line stays on stdout.
        Err((how, line)) => {
            if let Some(l) = line {
                println!("{l}");
            }
            Ok(Err(how))
        }
    }
}

/// When the loop draws: after an event (the loop's or the terminal's), on
/// a new tick of the bot or the dots, and, while something is in flight
/// or a timed hint shows, when the second changes (so the time keeps
/// counting once a second when the dots are still). Idle, nothing: the
/// 50 ms poll never redraws by itself.
#[derive(Debug, Default)]
pub struct Redraw {
    last: Option<(u32, u8, u64, (bool, bool))>,
    dirty: bool,
    /// Frames drawn (tests read it).
    pub draws: u64,
}

impl Redraw {
    /// Something changed: the next check draws.
    pub fn touch(&mut self) {
        self.dirty = true;
    }

    /// True (and counted) when a frame is due for `pane`, `elapsed` after
    /// the screen opened.
    pub fn due(&mut self, pane: &PaneState, elapsed: Duration) -> bool {
        // A notice showing redraws each second, so its row clears on time.
        let clock = pane.in_flight() || pane.ctrl_c_hint() || pane.notice_shown().is_some();
        // A reaction or a child's done face ending is drawn, reduced
        // motion too, so the face never stays on a state that ended.
        let key = (
            pane.wait_tick,
            pane.header_face_frame,
            if clock { elapsed.as_secs() } else { 0 },
            (pane.reaction_live(), pane.team_running()),
        );
        if self.dirty || self.last != Some(key) {
            self.dirty = false;
            self.last = Some(key);
            self.draws += 1;
            true
        } else {
            false
        }
    }
}

/// Advances only frames used by the compact face and activity indicators.
fn advance_pane_animation(pane: &mut PaneState, elapsed: Duration) {
    let tick = govrun_tui::MascotMode::Animate.tick(elapsed);
    pane.header_face_frame = if pane.info.mascot && pane.info.animate && !pane.reduced_motion {
        let frame = full::header_face_frame(tick);
        if full::fresh(pane) {
            frame
        } else if pane.block_shown.get() {
            // The mascot block keeps the face after the first prompt
            // where the last frame drew it: its blink goes on.
            // No block (a small tile or terminal), no head to move.
            frame
        } else {
            0
        }
    } else {
        0
    };
    pane.wait_tick = if pane.wants_tick() {
        pane.live_tick(tick)
    } else {
        pane.idle_tick(tick)
    };
}

/// `/cost`'s first line: the spend as the status line shows it, starred
/// when priced ([`govrun_tui::brand::COST_ESTIMATE_NOTE`] ends `/agents`),
/// `free` with no star for a model whose prices are all zero, the turns,
/// the compactions and the model.
/// `/decide test`'s one question id.
pub const DECISION_TEST_QUESTION: &str = "is_ok";
/// `/decide test`'s purpose, as the audit and the drawer name it.
pub const DECISION_TEST_PURPOSE: &str = "decision test";

/// `/decide test`'s line: `decision test · jev-latest · is_ok yes
/// (p 0.94) · confidence – · 412 ms · $0.0000`.
pub fn decision_test_line(r: &govrun_provider::DecisionResponse) -> String {
    use govrun_provider::AnswerKind;
    let (answer, confidence) = match r.answers.first().map(|a| &a.kind) {
        Some(AnswerKind::YesNo { probability }) => (
            format!(
                "{} (p {probability:.2})",
                if *probability >= 0.5 { "yes" } else { "no" }
            ),
            None,
        ),
        Some(AnswerKind::Choice {
            choice, confidence, ..
        }) => (choice.clone(), *confidence),
        Some(AnswerKind::Score {
            level, confidence, ..
        }) => (level.clone(), *confidence),
        Some(AnswerKind::Refusal) | None => ("refused".to_string(), None),
    };
    let cost = match r.cost_usd {
        Some(c) => govrun_core::money::usd_text_f64(c),
        None => "cost unknown".to_string(),
    };
    format!(
        "{DECISION_TEST_PURPOSE} · {} · {DECISION_TEST_QUESTION} {} · confidence {} · {} ms · {cost}",
        pane::shown(&r.model),
        pane::shown(&answer),
        confidence.map_or_else(|| "–".to_string(), |c| format!("{c:.2}")),
        r.latency_ms
    )
}

pub fn cost_spend_line(p: &PaneState) -> String {
    let t = &p.totals;
    let spend = if t.free && p.spend_micro_usd() == 0 {
        "free".to_string()
    } else if t.priced {
        format!("{}*", pane::spend_text(p))
    } else {
        pane::spend_text(p)
    };
    format!(
        "spend {spend} · {} · {} · model {}",
        pane::plural(t.turns.max(p.turn), "turn", "turns"),
        pane::plural(t.compactions, "compaction", "compactions"),
        p.model_pair(&t.model)
    )
}

/// `/cost`'s decision line, inside the spend: `decisions · 2 asked ·
/// jev-latest · $0.0001`; `None` before any decision call.
pub fn cost_decisions_line(p: &PaneState) -> Option<String> {
    if p.decisions.is_empty() {
        return None;
    }
    let micro: u64 = p.decisions.iter().map(|d| d.cost_micro).sum();
    let mut line = format!(
        "decisions · {} asked · {} · {}",
        p.decisions.len(),
        p.decision.as_deref().unwrap_or("off"),
        govrun_core::money::usd_text(micro)
    );
    let yours = p
        .decisions
        .iter()
        .filter(|d| d.purpose == govrun_govern::decided::USER_PURPOSE)
        .count();
    if yours > 0 {
        line.push_str(&format!(" · {yours} by you"));
    }
    Some(line)
}

/// `/cost`'s one cache line: the status's share and the drawer's reads,
/// writes and savings together (`cache 42% · reads 412k · writes 38k ·
/// saved ≈ $0.91`), never two lines saying the same thing; `None` when
/// neither is known.
/// `/brief`: the brief, then each project instruction file read beside it
/// (`[brief] also`) with its path, as the model gets them.
pub fn brief_lines(ws: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut brief_tokens = 0;
    match std::fs::read_to_string(ws.join(wiring::BRIEF_PATH)) {
        Ok(t) if !t.trim().is_empty() => {
            brief_tokens = govrun_context::TokenCounter::count(&govrun_context::Heuristic, &t);
            out.push(t.trim_end().to_string());
        }
        _ => out.push("no brief yet: govrun init writes .govrun/brief.md".to_string()),
    }
    let names = wiring::load_policy(ws)
        .map(|p| p.brief.instruction_files())
        .unwrap_or_default();
    for f in wiring::instruction_files(ws, &names, brief_tokens) {
        out.push(format!("{} · {} tokens", f.path, f.tokens));
        out.push(f.text);
    }
    out
}

fn cost_cache_line(status: &str, drawer: &str) -> Option<String> {
    let status = status.trim();
    let detail = drawer.trim();
    let detail = detail.strip_prefix("cache ").unwrap_or(detail).trim();
    match (status.is_empty(), detail.is_empty()) {
        (true, true) => None,
        (false, true) => Some(status.to_string()),
        (true, false) => Some(format!("cache {detail}")),
        (false, false) => Some(format!("{status} · {detail}")),
    }
}

fn drive(h: &mut Harness, prompt: Option<String>) -> std::io::Result<Finish> {
    use crossterm::event;
    use crossterm::terminal;
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;

    terminal::enable_raw_mode()?;
    let mut out = std::io::stdout();
    // Full screen and the hosted tile both take mouse reports (the wheel
    // scrolls, a click expands a tool row; the launcher forwards them into
    // the tile once the tile turns mouse mode on). `TERM=dumb` gets neither
    // the alternate screen nor the mouse.
    let takes_mouse = h.standalone || h.pane.info.hosted;
    let plan = term::screen_plan(
        h.pane.info.caps.unwrap_or_else(govrun_tui::term_caps),
        takes_mouse,
        h.pane.mouse_off,
    );
    if let Err(e) = term::enter_screen(&mut out, plan) {
        // It may have failed partway (alternate screen or mouse already
        // on): give back everything, not only raw mode.
        let _ = terminal::disable_raw_mode();
        term::set_active(true);
        term::restore();
        return Err(e);
    }
    // Shift-Enter reaches the pane apart from Enter only with keyboard
    // enhancement; without it the keys overlay says Alt-Enter.
    // Active first, so a panic from here on restores (and pops) it.
    term::install_panic_hook();
    term::set_active(true);
    h.pane.info.shift_enter = h.standalone && term::push_keyboard_enhancement(&mut out);
    // Standalone, the window title names the harness and the agent; in a
    // launcher's tile the launcher owns it.
    let _ = term::set_title(
        &mut out,
        term::owns_title(h.standalone, h.pane.info.hosted, plan.alternate),
        &h.name,
    );
    let restore = term::restore;
    // The session socket: another terminal attaches as one more screen
    // (`govrun attach`). Without one the harness runs as before.
    if h.screens.is_none() {
        h.screens = screens::Screens::start(h.task_id, &h.workspace)
            .ok()
            .map(Arc::new);
    }
    let backend = screens::Multi::new(CrosstermBackend::new(std::io::stdout()), h.screens.clone());
    let mut term = match Terminal::new(backend) {
        Ok(t) => t,
        Err(e) => {
            restore();
            return Err(e);
        }
    };
    // The governance drawer starts open where it fits beside the
    // transcript, unless the user hid it with `g` last time.
    let saved = match drawer_for_this_run() {
        Some(open) => Ok(open),
        None => govrun_core::config::governance_setting(h.user_config.as_deref()),
    };
    let open = match saved {
        Ok(open) => open,
        Err(line) => {
            h.pane.apply(PaneEvent::Muted(line));
            true
        }
    };
    if let Ok(size) = term.size() {
        h.pane.open_drawer_at_start(size.width, open);
    }
    // Voice on from the last session: the engine warms in the background.
    if h.pane.voice.on {
        h.voice_warm();
    }
    if let Some(p) = prompt {
        h.submit(&p);
    }
    let opened = std::time::Instant::now();
    let mut redraw = Redraw::default();
    #[cfg(unix)]
    let mut hangup = screens::Hangup::default();
    // Caught from the start: a closed terminal stops the session's jobs
    // before the session ends as a hang-up always ended it.
    #[cfg(unix)]
    hangup.arm();
    #[cfg(unix)]
    let terminated = screens::Terminated::arm();
    // An event was just read: crossterm may hold more.
    let mut more_input = false;
    let watch = h
        .end_watch
        .get_or_insert_with(|| {
            let log = h.audit.dir().join(govrun_audit::EXIT_LOG);
            lifecycle::EndWatch::arm(h.jobs.clone(), Some(log))
        })
        .clone();
    let result = (|| -> std::io::Result<Finish> {
        loop {
            watch.set_socket(h.screens.as_ref().map(|s| s.path()));
            watch.set_others(term.backend().attached());
            if h.pump() {
                redraw.touch();
            }
            if h.voice_tick() {
                redraw.touch();
            }
            h.remember_drawer();
            if let Some(sc) = h.screens.clone() {
                for (first, ev) in sc.drain_tagged() {
                    redraw.touch();
                    // Attached screens type and read; the first screen
                    // keeps control (asks, settings, quitting): the
                    // harness's own terminal, or the launcher's tile once
                    // the harness grew into the launcher.
                    let f = if first {
                        on_input(h, ev)
                    } else {
                        on_attached_input(h, ev)
                    };
                    if let Some(f) = f {
                        return Ok(f);
                    }
                }
                if sc.take_changed() {
                    // A screen came, went or resized: every screen gets
                    // the whole next frame.
                    let _ = term.clear();
                    redraw.touch();
                    #[cfg(unix)]
                    if sc.count() > 0 {
                        hangup.arm();
                    }
                }
                h.pane.screens = sc.count() + usize::from(!term.backend().local_lost());
            }
            // The harness's own window closed: with another screen
            // attached it keeps running there; alone the session ends
            // cleanly (`lifecycle`).
            #[cfg(unix)]
            if hangup.fired() {
                if term.backend().attached() > 0 {
                    term.backend_mut().lose_local();
                } else {
                    // The terminal closed: the session ends (the jobs' own
                    // groups never hear it, so they stop here first).
                    return Ok(end_on_signal(h));
                }
            }
            // SIGTERM: the session ends the same way.
            #[cfg(unix)]
            if terminated.fired() {
                return Ok(end_on_signal(h));
            }
            // Windows: the console is closing.
            #[cfg(windows)]
            if watch.ending() {
                return Ok(end_on_signal(h));
            }
            // No launcher records this task's finish any more.
            if term.backend().local_lost() && !h.standalone {
                h.adopted = true;
            }
            // `n n` or `/launcher`: the launcher takes this terminal, the
            // session its first tile.
            if std::mem::take(&mut h.grow_wanted) {
                grow_here(h, &mut term, plan);
                redraw.touch();
            }
            // The launcher this harness grew into closed while the session
            // runs on: this terminal shows the session again.
            if h.grown.as_mut().is_some_and(|g| g.ended()) && term.backend().local_lost() {
                let mut g = h.grown.take();
                let pid = g.as_ref().map(|g| g.pid());
                let reason = g.as_mut().and_then(|g| g.reason());
                let released = std::mem::take(&mut h.releasing);
                if let Some(sc) = &h.screens {
                    sc.forget_first();
                }
                if take_back(h, &mut term, plan).is_err() {
                    // The terminal is gone too: ended as a hang-up ends it.
                    return Ok(Finish::Interrupted);
                }
                if let (Some(gate), Some(pid)) = (h.gate_now(), pid) {
                    gate.record_handover("harness", pid);
                }
                let line = if released && reason.is_none() {
                    LAUNCHER_OFF.to_string()
                } else {
                    grew_back_line(reason.as_deref())
                };
                h.pane.apply(PaneEvent::Info(line));
                redraw.touch();
            }
            advance_pane_animation(&mut h.pane, opened.elapsed());
            if h.pane.fatal.is_some() {
                term.draw(|f| pane::render(f, f.area(), &h.pane))?;
                std::thread::sleep(Duration::from_millis(1500));
                return Ok(Finish::Failed);
            }
            if redraw.due(&h.pane, opened.elapsed()) {
                term.draw(|f| pane::render(f, f.area(), &h.pane))?;
            }
            // Without its own terminal only the screens type (a detached
            // harness waits for the next `govrun attach`).
            if term.backend().local_lost() {
                std::thread::sleep(TICK);
                continue;
            }
            // The terminal's input first: a hung-up terminal ends the
            // session here (a read of it would spin), the same way as a
            // hang-up signal.
            // crossterm is asked only when there is input, or right after
            // an event (it may hold more already read): its read of a
            // hung-up terminal spins whatever the timeout.
            let tty = lifecycle::wait_tty(if more_input { Duration::ZERO } else { TICK });
            let wait = match tty {
                Some(lifecycle::Tty::HungUp) if term.backend().attached() > 0 => {
                    term.backend_mut().lose_local();
                    continue;
                }
                Some(lifecycle::Tty::HungUp) => {
                    term.backend_mut().lose_local();
                    return Ok(end_on_signal(h));
                }
                Some(lifecycle::Tty::Idle) if !more_input => continue,
                Some(_) => Duration::ZERO,
                None => TICK,
            };
            let ready = match event::poll(wait) {
                Ok(r) => r,
                Err(_) if term.backend().attached() > 0 => {
                    term.backend_mut().lose_local();
                    continue;
                }
                Err(e) => return Err(e),
            };
            more_input = ready;
            if !ready {
                continue;
            }
            // A key, a paste, a click or a resize: draw after it.
            redraw.touch();
            if let Some(f) = on_input(h, event::read()?) {
                return Ok(f);
            }
        }
    })();
    // A hung-up terminal gets no more writes: nothing to restore.
    if h.tty_gone {
        term::set_active(false);
        return result;
    }
    // A plain screen keeps its last frame in the scrollback: drawn once
    // more without the palette (or any overlay) before the exit lines go
    // below it.
    if !plan.alternate && h.pane.close_overlays_for_exit() {
        let _ = term.draw(|f| pane::render(f, f.area(), &h.pane));
    }
    restore();
    result
}

/// A hang-up, a TERM or a closed console ends the session: the jobs
/// stop with a short grace, and the session finishes as on `/quit` (log,
/// audit, receipt), within [`lifecycle::END_LIMIT`].
fn end_on_signal(h: &mut Harness) -> Finish {
    h.signalled = true;
    // First: a terminal that hung up gets no further write.
    h.tty_gone = h.tty_gone || !lifecycle::tty_open();
    let stopped = h.jobs.stop_all_within(lifecycle::JOB_GRACE);
    if let Some(g) = h.gate_now() {
        for j in &stopped {
            g.job_stopped("session end", &j.id, &j.command);
        }
    }
    Finish::Completed
}

/// The harness's terminal behind [`screens::Multi`].
type LocalTerm =
    ratatui::Terminal<screens::Multi<ratatui::backend::CrosstermBackend<std::io::Stdout>>>;

/// Grows into the launcher in this terminal: the harness lets go of the
/// terminal (it keeps running here, its frames going to its screens), and
/// the launcher starts on it with the session as its first tile. The
/// launcher gets a one-time token on its standard input and vouches with
/// it; then the one screen it starts itself is the session's first (see
/// [`screens::Screens::expect_first`]). The session is never restarted.
/// When the launcher cannot start, the harness takes the terminal back and
/// the launcher opens in a new window as below [`GROW_COLS`] x
/// [`GROW_ROWS`].
fn grow_here(h: &mut Harness, tty: &mut LocalTerm, plan: term::ScreenPlan) {
    let new_window = |h: &mut Harness| {
        let line = launcher_line(&h.windows, &h.workspace);
        h.pane.apply(PaneEvent::Info(line));
    };
    let (Some(sc), Some(token)) = (h.screens.clone(), grow_token()) else {
        return new_window(h);
    };
    // A plain terminal (no alternate screen) keeps the harness alone.
    if !plan.alternate || h.grow.is_none() {
        return new_window(h);
    }
    // Keys already typed stay with the harness's terminal, never the
    // launcher's: dropped, as the screen changes under them.
    while crossterm::event::poll(Duration::ZERO).unwrap_or(false) {
        let _ = crossterm::event::read();
    }
    hold_signals(h);
    term::restore();
    tty.backend_mut().lose_local();
    let task = h.task_id;
    let started = h.grow.as_mut().map(|grow| grow(task));
    let handed = match started {
        Some(Ok(mut g)) => {
            sc.expect_first(token.clone(), g.pid());
            match g.hand(&token) {
                Ok(()) => Ok(g),
                Err(e) => {
                    g.wait();
                    Err(e)
                }
            }
        }
        Some(Err(e)) => Err(e),
        None => Err(std::io::Error::other("no launcher")),
    };
    match handed {
        Ok(g) => {
            if let Some(gate) = h.gate_now() {
                gate.record_handover("launcher", g.pid());
            }
            h.grown = Some(g);
            // Drawn as the launcher's tiles draw the harness: one status
            // line and a compact welcome, the header the launcher's.
            h.pane.info.hosted = true;
            h.pane.info.tile = true;
            h.pane.info.shift_enter = false;
            h.pane.mark_changed();
        }
        Err(e) => {
            sc.forget_first();
            let back = take_back(h, tty, plan);
            let line = launcher_line(&h.windows, &h.workspace);
            h.pane
                .apply(PaneEvent::Info(format!("launcher: {e} · {line}")));
            if back.is_err() {
                h.pane.fatal = Some("terminal: could not take the terminal back".into());
            }
        }
    }
}

/// While the terminal is the launcher's, Ctrl-C and Ctrl-\ in a moment
/// out of raw mode reach the whole foreground group: the harness takes
/// them as no-ops so the session lives on.
fn hold_signals(h: &mut Harness) {
    #[cfg(unix)]
    if h.held_signals.is_empty() {
        for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGQUIT] {
            let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
            if let Ok(id) = signal_hook::flag::register(sig, seen) {
                h.held_signals.push(id);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = h;
}

/// The harness alone again: Ctrl-C and Ctrl-\ as they were (raw mode
/// keeps them keys).
fn release_signals(h: &mut Harness) {
    #[cfg(unix)]
    for id in h.held_signals.drain(..) {
        signal_hook::low_level::unregister(id);
    }
    #[cfg(not(unix))]
    let _ = h;
}

/// Takes this terminal back after the launcher let go of it: the
/// harness alone again, as before it grew.
fn take_back(h: &mut Harness, tty: &mut LocalTerm, plan: term::ScreenPlan) -> std::io::Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    release_signals(h);
    let mut out = std::io::stdout();
    term::enter_screen(&mut out, plan)?;
    term::set_active(true);
    h.pane.info.shift_enter = term::push_keyboard_enhancement(&mut out);
    let _ = term::set_title(
        &mut out,
        term::owns_title(h.standalone, false, plan.alternate),
        &h.name,
    );
    tty.backend_mut()
        .regain_local(ratatui::backend::CrosstermBackend::new(std::io::stdout()));
    h.pane.info.hosted = false;
    h.pane.info.tile = false;
    h.pane.mark_changed();
    tty.clear()
}

/// `/egress`'s lines for `policy`: your `[egress] allow` and `[floor]
/// acknowledged`, then the repository's proposals and whether they apply.
pub fn egress_lines(policy: &govrun_govern::Policy, confirmed: bool) -> Vec<String> {
    let list = |v: Vec<String>| {
        if v.is_empty() {
            "none".to_string()
        } else {
            v.join(", ")
        }
    };
    let names = |v: &[govrun_govern::floor::Category]| {
        list(v.iter().map(|c| c.name().to_string()).collect())
    };
    let mut out = vec![
        format!(
            "egress: yours · {} ([egress] allow in your config)",
            list(policy.user_egress_allow.clone())
        ),
        format!(
            "floor acknowledged: yours · {} ([floor] acknowledged in your config)",
            names(&policy.user_floor_acknowledged)
        ),
    ];
    if !policy.has_repo_proposals() {
        out.push("repository: proposes nothing".to_string());
        return out;
    }
    let state = if confirmed {
        "confirmed, applied"
    } else {
        "proposed, not applied"
    };
    if !policy.repo_egress_allow.is_empty() {
        out.push(format!(
            "egress: repository · {} · {state}",
            policy.repo_egress_allow.join(", ")
        ));
    }
    if !policy.repo_floor_acknowledged.is_empty() {
        out.push(format!(
            "floor acknowledged: repository · {} · {state}",
            names(&policy.repo_floor_acknowledged)
        ));
    }
    if let Some(line) = policy.proposals_line(confirmed) {
        out.push(line);
    }
    out
}

/// The lines `/roots` shows: the workspace, the configured readable
/// folders and this session's read grants (`forget` drops the grants).
pub fn roots_lines(
    workspace: &std::path::Path,
    fence: Option<&govrun_tools::Fence>,
    forget: bool,
) -> Vec<String> {
    let mut out = vec![format!("workspace · {}", workspace.display())];
    // Where the shell is, when a `cd` moved it.
    if let Some(f) = fence
        && f.shell_cwd() != f.workspace()
    {
        out.push(format!(
            "· shell · {} · bash calls start here",
            f.shell_cwd().display()
        ));
    }
    let (configured, grants) = match fence {
        Some(f) => (f.extra_roots().to_vec(), f.grants()),
        None => (govrun_core::config::readable_roots(), Vec::new()),
    };
    for r in configured {
        out.push(format!(
            "· read · {} · [workspace] read in the user config",
            r.display()
        ));
    }
    if forget {
        let n = fence.map_or(0, |f| f.forget_grants() + f.web().forget());
        out.push(format!(
            "{} dropped · reads outside ask again",
            if n == 1 {
                "1 session grant".to_string()
            } else {
                format!("{n} session grants")
            }
        ));
        return out;
    }
    let added = fence.map(|f| f.write_roots()).unwrap_or_default();
    for a in &added {
        out.push(format!("· read+write · {} · this session", a.display()));
    }
    for g in &grants {
        out.push(format!("· read · {} · this session only", g.display()));
    }
    let sites = fence.map(|f| f.web().hosts()).unwrap_or_default();
    for h in &sites {
        out.push(format!("· web · {h} · this session only"));
    }
    if grants.is_empty() && sites.is_empty() && added.is_empty() {
        out.push("no session grants · a read outside asks first".to_string());
    } else {
        out.push("/roots forget drops this session's grants · [workspace] read in the user config keeps one".to_string());
    }
    out
}

/// What an attached screen gets for typing on the "key needed" card.
pub const KEY_FIRST_SCREEN: &str = "the key card takes a key on the first screen only";

/// What an attached screen may not do, and the line it gets instead;
/// `None` when the action is a screen's to take. The first screen (the
/// harness's own terminal, or the launcher's tile) keeps full control.
pub fn attached_refusal(a: &PaneAction) -> Option<String> {
    match a {
        // `s` and `p` keep an answer (`p` writes the project's policy):
        // the first screen's, like every setting.
        PaneAction::Answer { .. }
        | PaneAction::Remember { .. }
        | PaneAction::ConfirmRule { .. } => Some(screens::ASK_ELSEWHERE.to_string()),
        // The model's question is answered on the first screen.
        PaneAction::Reply { .. } => Some(govrun_tools::tools::ask_user::FIRST_SCREEN.to_string()),
        PaneAction::Exit { .. } | PaneAction::Cancel => {
            Some("only the first screen ends or stops this session · Ctrl-C here detaches".into())
        }
        PaneAction::ListPick { .. } | PaneAction::ListKey { .. } => {
            Some("picks are made on the first screen".into())
        }
        PaneAction::SessionKey { .. } => Some(KEY_FIRST_SCREEN.into()),
        PaneAction::SaveDelegation(_) | PaneAction::DelegationKept => {
            Some("picks are made on the first screen".into())
        }
        PaneAction::DecideAsk(_) => None,
        PaneAction::DecisionPick(_) => Some("picks are made on the first screen".into()),
        PaneAction::Slash(cmd) => {
            screens::refused_slash(cmd).map(|name| format!("{name} runs on the first screen only"))
        }
        // `!command` runs a shell as the user: the first screen's to do.
        PaneAction::Run(_) => Some("!commands run on the first screen only".into()),
        // A plain line (queued while a turn runs, or a new turn) is
        // allowed; one carrying a refused command or `!` is not.
        PaneAction::Submit(text) => {
            let t = text.trim_start();
            if t.starts_with('!') {
                Some("!commands run on the first screen only".into())
            } else {
                screens::refused_slash(t)
                    .map(|name| format!("{name} runs on the first screen only"))
            }
        }
        // Reading: an attached screen may copy what it shows.
        PaneAction::Copy(_) => None,
        // A rating on the proactive line is the user's answer anywhere.
        PaneAction::Rate(_) | PaneAction::RateSkip => None,
        PaneAction::PasteImage | PaneAction::Attach(_) => {
            Some("images are attached on the first screen only".into())
        }
        // The microphone is the first screen's machine's.
        PaneAction::VoiceStart | PaneAction::VoiceStop | PaneAction::VoiceInstall => {
            Some("voice runs on the first screen only".into())
        }
        PaneAction::VoiceCancel => None,
        PaneAction::None => None,
    }
}

/// One input event from an attached screen: typing and reading, never an
/// answer, a setting or an exit ([`attached_refusal`]). Mouse: the wheel
/// only.
fn on_attached_input(h: &mut Harness, ev: crossterm::event::Event) -> Option<Finish> {
    use crossterm::event::{Event as TermEvent, MouseEventKind};
    // The "key needed" card is typed into on the first screen only.
    if h.pane.key_card.is_some() && matches!(ev, TermEvent::Key(_) | TermEvent::Paste(_)) {
        if matches!(&ev, TermEvent::Key(k) if k.kind == crossterm::event::KeyEventKind::Press) {
            h.pane.hint = Some(KEY_FIRST_SCREEN.to_string());
        }
        return None;
    }
    let a = match ev {
        TermEvent::Key(k) => h.pane.on_key(k),
        TermEvent::Mouse(m)
            if h.standalone
                && matches!(
                    m.kind,
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                ) =>
        {
            h.pane.on_mouse(m)
        }
        TermEvent::Mouse(_) => return None,
        other => return on_input(h, other),
    };
    match attached_refusal(&a) {
        None => h.act(a),
        Some(why) => {
            if a == PaneAction::VoiceStart {
                // The pane began a recording the first screen never opened.
                h.pane.voice_start_failed(Some(why));
                return None;
            }
            if matches!(a, PaneAction::Answer { .. } | PaneAction::Reply { .. }) {
                h.pane.hint = Some(why);
            } else {
                h.pane.apply(PaneEvent::Info(why));
            }
            // A refused pick on the decision list: the `/decide` card set
            // aside comes back now, not one key late.
            h.decide_card_due();
            None
        }
    }
}

/// One input event from any screen: the harness's own terminal or an
/// attached one. `Some` when it ends the session.
fn on_input(h: &mut Harness, ev: crossterm::event::Event) -> Option<Finish> {
    use crossterm::event::Event as TermEvent;
    match ev {
        TermEvent::Key(k) => {
            let a = h.pane.on_key(k);
            h.act(a)
        }
        // A paste on the "key needed" card goes to its masked field only.
        TermEvent::Paste(s) if h.pane.key_card.is_some() => {
            if let Some(c) = h.pane.key_card.as_mut() {
                c.paste(&s);
            }
            None
        }
        // A paste while a list is open would land in the hidden input:
        // dropped.
        TermEvent::Paste(_) if h.pane.list.is_some() => None,
        // The `/decide` card takes a paste into the row being typed.
        TermEvent::Paste(s) if h.pane.decide_card.is_some() => {
            if let Some(c) = h.pane.decide_card.as_mut() {
                c.paste(&s);
            }
            None
        }
        // A `/decide … @paste` waits: the paste is its state, never typed.
        TermEvent::Paste(s) if h.decide_paste.is_some() => {
            h.decide_with_paste(&s);
            None
        }
        TermEvent::Paste(s) => {
            h.pane.disarm_grow();
            h.pane.input.push_str(&s.replace('\r', "\n"));
            None
        }
        TermEvent::Mouse(m) if h.standalone || h.pane.info.hosted => {
            let a = h.pane.on_mouse(m);
            h.act(a)
        }
        _ => None,
    }
}

// ---- the headless child ---------------------------------------------------

/// What `govrun run` (a team's separate-session child) runs with.
pub struct HeadlessArgs {
    pub task_id: Uuid,
    pub model: String,
    pub prompt: String,
    pub cwd: PathBuf,
    /// The tools the parent allowed (`GOVRUN_CHILD_TOOLS`); `None` keeps all.
    pub tools: Option<Vec<String>>,
    /// Spend limit in micro-dollars (`GOVRUN_CHILD_BUDGET_MICRO_USD`).
    pub budget_micro_usd: Option<u64>,
    /// The session log to write (`GOVRUN_CHILD_LOG`): must be under
    /// `<cwd>/.govrun/sessions`.
    pub log: Option<PathBuf>,
    /// The parent's gate mode (`--mode`); the child never runs less strict.
    pub parent_mode: Option<String>,
    /// The parent session's `ask` and `deny` settings (`--perm`).
    pub perms: Vec<(String, govrun_core::VerdictKind)>,
    /// The spend so far in micro-dollars, kept current while the child
    /// runs, so the cost file can be written on any exit.
    pub spent: Arc<AtomicU64>,
    pub audit: Arc<dyn AuditSink>,
    pub providers: ProviderFactory,
    /// The user's `[budget]`; `None` reads the user config (a test passes
    /// its own). The workspace policy tightens it, as interactively.
    pub budget: Option<govrun_core::budget::Limits>,
    /// The audit folder the month limit reads.
    pub audit_dir: Option<PathBuf>,
    /// The child's own limit-wait settings; `None` reads `[limits]` from
    /// the user config (a test passes its own).
    pub limit_wait: Option<govrun_core::limits::LimitWait>,
    /// The parent's (`--resume-on-reset`, `--limit-wait-max`): whether it
    /// waits at all and its cap. The child never waits longer, or when
    /// the parent does not.
    pub parent_limit: Option<(bool, Duration)>,
}

/// A separate-session child's limit wait: its own, off when the parent's
/// is off, and capped by the parent's cap.
pub fn child_limit_wait(
    own: govrun_core::limits::LimitWait,
    parent: Option<(bool, Duration)>,
) -> govrun_core::limits::LimitWait {
    let mut w = own;
    if let Some((on, cap)) = parent {
        w.enabled &= on;
        w.max_wait = w.max_wait.min(cap);
    }
    w
}

/// Keeps the text after the last tool call (the child's answer), the
/// spend so far, and the last error note (a model call that failed).
#[derive(Default)]
struct AnswerObserver(Mutex<String>, Arc<AtomicU64>, Mutex<Option<String>>);

impl govrun_agent::TurnObserver for AnswerObserver {
    fn text_delta(&self, s: &str) {
        if let Ok(mut t) = self.0.lock() {
            t.push_str(s);
        }
    }
    fn tool_started(&self, _call: &govrun_agent::ToolCallView) {
        if let Ok(mut t) = self.0.lock() {
            t.clear();
        }
    }
    fn tool_finished(&self, _c: &govrun_agent::ToolCallView, _o: &str, _v: &str) {}
    fn status(&self, l: govrun_agent::StatusLine) {
        self.1.fetch_max(l.cost_micro_usd, Ordering::Relaxed);
    }
    fn context_line(&self, _l: &str) {}
    fn ask(&self, _a: govrun_agent::AskView) {}
    fn note(&self, k: govrun_agent::NoteKind, t: &str) {
        if matches!(k, govrun_agent::NoteKind::Error)
            && let Ok(mut e) = self.2.lock()
        {
            *e = Some(t.to_string());
        }
    }
    /// The parent's runner reads these stderr lines and counts this child
    /// as waiting for a limit.
    fn limit_wait(&self, line: Option<&str>) {
        let word = if line.is_some() { "on" } else { "off" };
        eprintln!("{}{word}", govrun_team::runner::LIMIT_WAIT_MARK);
    }
}

/// `log` resolved under `<ws>/.govrun/sessions`, or an error naming it.
/// A link is refused at every step below the workspace (`.govrun`,
/// `sessions`, any folder under it) and as the file itself, so the log is
/// never written through one.
pub fn child_log_path(ws: &Path, log: &Path) -> Result<PathBuf, String> {
    let refuse = || {
        format!(
            "the child's session log must be under .govrun/sessions: {}",
            log.display()
        )
    };
    let linked = |p: &Path| {
        format!(
            "the child's session log is never written through a link: {}",
            p.display()
        )
    };
    // `.govrun` and `sessions`: plain folders, made when missing (and
    // re-checked after, so a link planted meanwhile is refused).
    let mut sessions = ws.to_path_buf();
    for part in [".govrun", "sessions"] {
        sessions.push(part);
        match std::fs::symlink_metadata(&sessions) {
            Ok(m) if m.file_type().is_symlink() => return Err(linked(&sessions)),
            Ok(m) if !m.is_dir() => return Err(refuse()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&sessions)
                    .map_err(|e| format!("{}: {e}", sessions.display()))?;
                let m = std::fs::symlink_metadata(&sessions)
                    .map_err(|e| format!("{}: {e}", sessions.display()))?;
                if m.file_type().is_symlink() || !m.is_dir() {
                    return Err(linked(&sessions));
                }
            }
            Err(e) => return Err(format!("{}: {e}", sessions.display())),
        }
    }
    let root = sessions
        .canonicalize()
        .map_err(|e| format!("{}: {e}", sessions.display()))?;
    // Every component of the given path below the workspace, and the
    // file when it exists: no link.
    let abs = if log.is_relative() {
        ws.join(log)
    } else {
        log.to_path_buf()
    };
    let ws_real = ws.canonicalize().map_err(|_| refuse())?;
    let base = if abs.starts_with(ws) {
        ws.to_path_buf()
    } else if abs.starts_with(&ws_real) {
        ws_real
    } else {
        return Err(refuse());
    };
    for step in abs
        .ancestors()
        .take_while(|a| *a != base && a.starts_with(&base))
    {
        if std::fs::symlink_metadata(step).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(linked(step));
        }
    }
    if let Ok(m) = std::fs::symlink_metadata(&abs)
        && !m.file_type().is_file()
    {
        return Err(refuse());
    }
    let parent = abs.parent().ok_or_else(refuse)?;
    let name = abs.file_name().ok_or_else(refuse)?;
    let parent = parent.canonicalize().map_err(|_| refuse())?;
    if !parent.starts_with(&root) {
        return Err(refuse());
    }
    Ok(parent.join(name))
}

/// Runs one headless task: the harness without a pane, limited to the
/// parent's tools and budget, writing its session log where the parent
/// asked. Returns the answer and the cost in micro-dollars.
pub fn run_headless(h: HeadlessArgs) -> Result<(String, u64), String> {
    let log = match &h.log {
        Some(l) => Some(child_log_path(&h.cwd, l)?),
        None => None,
    };
    let own_policy = wiring::load_policy(&h.cwd);
    let policy_budget = own_policy.as_ref().map(|p| p.budget).unwrap_or_default();
    let own = own_policy
        .map(|p| govrun_govern::Mode::resolve(false, &p))
        .unwrap_or(govrun_govern::Mode::Enforce);
    let mode = wiring::child_mode(h.parent_mode.as_deref(), own);
    // The parent's `ask` or `deny` settings take effect only when
    // enforced (the parent switched to enforce when it set them).
    let mode = if h.perms.is_empty() {
        mode
    } else {
        govrun_govern::Mode::Enforce
    };
    let observer = Arc::new(AnswerObserver(
        Mutex::new(String::new()),
        h.spent.clone(),
        Mutex::new(None),
    ));
    let input = wiring::BuildInput {
        workspace: h.cwd.clone(),
        user_config: None,
        model: h.model.clone(),
        enforce: false,
        auto_approve: false,
        manual: false,
        user_auto: None,
        auto_fallback: false,
        child: true,
        task_id: h.task_id,
        audit: h.audit.clone(),
        connection: govrun_app::Connection::NotConnected,
        link: None,
        observer: observer.clone(),
        providers: h.providers.clone(),
        cancel: Arc::new(Mutex::new(CancellationToken::new())),
        summary_timeout: wiring::SUMMARY_TIMEOUT,
        mode: Some(mode),
        summary_cost: None,
        team: wiring::TeamSetup::Off,
        permissions: govrun_govern::SessionPermissions::for_child(&h.perms),
        // Its own `[limits]`, never longer than the parent's cap, off when
        // the parent's wait is off.
        limit_wait: child_limit_wait(limit_wait_for(h.limit_wait, None).0, h.parent_limit),
        // A child's asks are never sent to a decision model.
        decision: govrun_govern::DecisionRouting::default(),
        goal: Default::default(),
        // Its jobs end with the run (the toolbox going ends them).
        jobs: Default::default(),
        remember: None,
    };
    let built = wiring::build(input)?;
    let mut cfg = built.cfg;
    let mut deps = built.deps;
    cfg.max_cost_micro_usd = h.budget_micro_usd;
    if let Some(tools) = &h.tools {
        let names: Vec<&str> = tools.iter().map(String::as_str).collect();
        deps.toolbox = deps.toolbox.with_allowlist(&names);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("starting the runtime: {e}"))?;
    let summary_cost = built.summary_cost.clone();
    runtime.block_on(async move {
        let mut agent = match &log {
            Some(path) => Agent::from_deps_at(cfg, deps, path),
            None => Agent::from_deps(cfg, deps),
        }
        .map_err(|e| e.to_string())?;
        // The user's budget and the policy's hold here too: a child run
        // stops at them as an interactive session does.
        let user = match h.budget {
            Some(l) => Ok(l),
            None => govrun_core::config::user_budget(),
        };
        let (budget, _) = spend_budget(user, policy_budget, h.audit_dir.as_deref(), 0);
        agent.set_spend_budget(budget);
        agent.set_image_config(image_config_from_user());
        let sc = summary_cost.clone();
        agent.set_outside_spend(govrun_agent::OutsideSpend {
            other: Arc::new(move || sc.load(Ordering::Relaxed)),
            children: Arc::new(|| 0),
            reserved: Arc::new(|| 0),
        });
        let turn = agent.run_turn(&h.prompt, CancellationToken::new()).await;
        let cost = agent.session_cost() + summary_cost.load(Ordering::Relaxed);
        h.spent.fetch_max(cost, Ordering::Relaxed);
        let report = turn.map_err(|e| e.to_string())?;
        // The sub-agent's task in the learning record.
        let row = govrun_learn::record::Row {
            at: chrono::Utc::now(),
            task_fingerprint: govrun_learn::record::fingerprint(&h.prompt),
            model: agent.model().id.clone(),
            attempt: 1,
            approach: govrun_learn::record::APPROACH_PLAIN.to_string(),
            check: "none".to_string(),
            exit: None,
            rating: None,
            quiet: Vec::new(),
            cost_usd: cost as f64 / 1_000_000.0,
            turns: 1,
            stop: learning::turn_stop_word(report.stop.word(), false).to_string(),
            tools: report.tool_calls,
            source: "subagent".to_string(),
            task: None,
        };
        if govrun_learn::record::append(&h.cwd, &row).is_ok() {
            agent.gate().record_learning(row.event());
        }
        let answer = observer
            .0
            .lock()
            .map(|t| t.trim().to_string())
            .unwrap_or_default();
        // A model call that failed (a rejected key, a provider down) is
        // a failed run with its reason, never an empty answer and exit 0;
        // the answer given before it stays on stdout for the parent.
        if report.stop == govrun_agent::StopCause::ProviderError {
            if !answer.is_empty() {
                use std::io::Write;
                let _ = writeln!(std::io::stdout(), "{answer}");
            }
            let why = observer.2.lock().ok().and_then(|e| e.clone());
            return Err(why.unwrap_or_else(|| "model call failed".to_string()));
        }
        Ok((answer, cost))
    })
}

/// The muted line when the session socket could not move to the new id: it
/// stayed under the old one, so say which and how to reach it.
fn rebind_failed_line(old: Uuid, e: &std::io::Error) -> String {
    let old8: String = old.to_string().chars().take(8).collect();
    format!(
        "screens · the session socket stayed on the old session {old8}: {e} · govrun attach {old8} still reaches it"
    )
}

#[cfg(test)]
mod rebind_line_tests {
    use super::*;

    #[test]
    fn a_failed_rebind_names_the_old_session_and_the_way_in() {
        let old = Uuid::new_v4();
        let old8 = &old.to_string()[..8];
        let e = std::io::Error::other("address in use");
        let line = rebind_failed_line(old, &e);
        assert!(
            line.contains(&format!("old session {old8}: address in use")),
            "{line}"
        );
        assert!(
            line.contains(&format!("govrun attach {old8} still reaches it")),
            "{line}"
        );
    }
}

#[cfg(test)]
mod lessons_tests {
    use super::*;

    fn seeded() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(".govrun/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        for id in ["a", "b"] {
            let text = format!(
                "{}\n{}\n",
                serde_json::json!({"t": "start", "model": "m", "window": 1000, "cwd": "/w",
                    "ts": chrono::Utc::now().to_rfc3339()}),
                serde_json::json!({"t": "tool", "turn": 1, "call_id": "c", "tool": "bash",
                    "input": {"command": "rm -rf build/"}, "summary": "blocked by policy",
                    "verdict": "blocked", "bytes": 1})
            );
            std::fs::write(dir.join(format!("{id}.jsonl")), text).unwrap();
        }
        d
    }

    #[test]
    fn no_lessons_flag_and_env_skip_everything() {
        let on = LessonsCfg::parse("");
        assert_eq!(
            on,
            LessonsCfg {
                enabled: true,
                since_days: 30
            }
        );
        let off = LessonsCfg::parse("[lessons]\nenabled = false\n");
        assert!(!off.enabled);
        assert_eq!(
            LessonsCfg::parse("[lessons]\nsince_days = 9000").since_days,
            365
        );
        let none = |_: &str| None;
        let set = |k: &str| (k == "GOVRUN_NO_LESSONS").then(|| "1".to_string());
        let zero = |k: &str| (k == "GOVRUN_NO_LESSONS").then(|| "0".to_string());
        assert!(lessons_on(&on, &none));
        assert!(lessons_on(&on, &zero));
        assert!(!lessons_on(&on, &set));
        assert!(!lessons_on(&off, &none));
        // `--no-lessons` (process state, never the environment).
        assert!(lessons_on_with(&on, &none, false));
        assert!(!lessons_on_with(&on, &none, true));
        // With lessons on, a history gives a block, a note and counts;
        // off installs no hook, so nothing is read and nothing recorded.
        let d = seeded();
        let audit = tempfile::tempdir().unwrap();
        let b = lessons_block_from(
            d.path(),
            Some(audit.path()),
            chrono::Duration::days(30),
            chrono::Utc::now(),
        )
        .unwrap();
        assert!(b.text.starts_with(govrun_learn::LESSONS_DATA_LINE));
        assert_eq!(b.lessons, Some((1, 2)));
        assert_eq!(b.note.as_deref(), Some("lessons: 1 from 2 sessions"));
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            lessons_block_from(
                empty.path(),
                Some(audit.path()),
                chrono::Duration::days(30),
                chrono::Utc::now()
            ),
            None
        );
    }
}

#[cfg(test)]
mod recall_tests {
    use super::*;

    #[test]
    fn compact_header_face_redraws_only_when_its_frame_changes() {
        let info = PaneInfo {
            model: "m".into(),
            enforced: false,
            standalone: true,
            session: String::new(),
            color: false,
            mascot: true,
            animate: true,
            shift_enter: false,
            mascot_mode: govrun_mascot::ColorMode::None,
            version: String::new(),
            connected: false,
            app_installed: false,
            app_configured: false,
            hosted: false,
            tile: false,
            window: 200_000,
            brief: false,
            launcher: false,
            colors16: false,
            caps: None,
        };
        let mut pane = PaneState::new(info);
        let mut redraw = Redraw::default();
        advance_pane_animation(&mut pane, Duration::ZERO);
        assert!(redraw.due(&pane, Duration::ZERO));
        // No startup sweep: idle, nothing redraws until the blink.
        for step in 1..118 {
            let elapsed = Duration::from_millis(step * 50);
            advance_pane_animation(&mut pane, elapsed);
            assert!(
                !redraw.due(&pane, elapsed),
                "unexpected idle redraw at {elapsed:?}"
            );
            assert_eq!(pane.header_face_frame, 0);
        }
        // Tick 71 (5.95 s) is the blink, tick 72 opens the eyes again.
        let blink = Duration::from_millis(5_950);
        advance_pane_animation(&mut pane, blink);
        assert_eq!(pane.header_face_frame, 1, "the welcome head blinks");
        assert!(redraw.due(&pane, blink));
        advance_pane_animation(&mut pane, Duration::from_secs(6));
        assert_eq!(pane.header_face_frame, 0);
        assert!(redraw.due(&pane, Duration::from_secs(6)));
        advance_pane_animation(&mut pane, Duration::from_millis(6_050));
        assert!(!redraw.due(&pane, Duration::from_millis(6_050)));
        assert_eq!(redraw.draws, 3);
        pane.info.hosted = true;
        pane.info.tile = true;
        advance_pane_animation(&mut pane, blink);
        assert_eq!(pane.header_face_frame, 1, "hosted fresh welcome blinks");
        pane.turn = 1;
        // A tile under 80x30 draws no block, so the head stays still; from
        // 80x30 the block's head blinks.
        let small = ratatui::layout::Rect::new(0, 0, 83, 24);
        pane.block_shown.set(full::mascot_block_shows(&pane, small));
        advance_pane_animation(&mut pane, blink);
        assert_eq!(
            pane.header_face_frame, 0,
            "hosted activity stops the welcome animation under 80x30"
        );
        let big = ratatui::layout::Rect::new(0, 0, 120, 40);
        pane.block_shown.set(full::mascot_block_shows(&pane, big));
        advance_pane_animation(&mut pane, blink);
        assert_eq!(pane.header_face_frame, 1, "the block's head blinks");
    }

    #[test]
    fn idle_draws_nothing_and_in_flight_draws_on_the_tick() {
        use std::time::Instant;
        let info = PaneInfo {
            model: "m".into(),
            enforced: false,
            standalone: true,
            session: String::new(),
            color: false,
            mascot: false,
            animate: true,
            shift_enter: false,
            mascot_mode: govrun_mascot::ColorMode::None,
            version: String::new(),
            connected: false,
            app_installed: false,
            app_configured: false,
            hosted: false,
            tile: false,
            window: 200_000,
            brief: false,
            launcher: false,
            colors16: false,
            caps: None,
        };
        let mut pane = PaneState::new(info);
        let mut r = Redraw::default();
        // Idle: the first frame, then nothing over five seconds of polls.
        for i in 0..100u64 {
            r.due(&pane, Duration::from_millis(i * 50));
        }
        assert_eq!(r.draws, 1);
        assert!(!pane.wants_tick());
        // An event draws once.
        r.touch();
        r.due(&pane, Duration::from_secs(5));
        assert_eq!(r.draws, 2);
        // In flight, animated: a frame per new tick.
        pane.begin_turn_at("go", Instant::now());
        assert!(pane.wants_tick());
        let before = r.draws;
        for i in 0..24u64 {
            let at = Duration::from_millis(5_000 + i * 50);
            pane.wait_tick = govrun_tui::MascotMode::Animate.tick(at);
            r.due(&pane, at);
        }
        assert!(r.draws - before >= 12, "{}", r.draws - before);
        // Still: no tick, the time counts once a second.
        pane.info.animate = false;
        assert!(!pane.wants_tick());
        let before = r.draws;
        for i in 0..40u64 {
            r.due(&pane, Duration::from_millis(10_000 + i * 50));
        }
        assert_eq!(r.draws - before, 2, "10 s and 11 s");
    }

    fn point(on: bool, pct: u8) -> AutoPoint {
        AutoPoint {
            on,
            pct,
            demote_pct: 40,
        }
    }

    #[test]
    fn compact_auto_shows_the_point_and_the_demotion_line() {
        let r = compact_auto_reply(&point(true, 60), slash::AutoArg::Show, false, None);
        assert_eq!(
            r.line,
            "auto compaction: on at 60% of the window · large results move out from 40%"
        );
        assert!(r.set_on.is_none() && r.set_pct.is_none());
        let off = compact_auto_reply(&point(false, 60), slash::AutoArg::Show, false, None);
        assert!(
            off.line.starts_with("auto compaction: off · "),
            "{}",
            off.line
        );
        assert!(off.line.contains("compacts once"), "{}", off.line);
        // Demotion never reads above the point.
        let low = compact_auto_reply(&point(true, 30), slash::AutoArg::Show, false, None);
        assert!(low.line.ends_with("from 30%"), "{}", low.line);
    }

    #[test]
    fn compact_auto_percent_sets_the_point_within_bounds() {
        let r = compact_auto_reply(&point(true, 60), slash::AutoArg::Pct(70), false, None);
        assert_eq!(r.set_pct, Some(70));
        assert_eq!(r.line, "auto compaction starts at 70% of the window");
        for bad in [9u8, 96] {
            let r = compact_auto_reply(&point(true, 60), slash::AutoArg::Pct(bad), false, None);
            assert_eq!(r.set_pct, None);
            assert!(r.line.contains("10–95%"), "{}", r.line);
        }
        assert_eq!(
            slash::parse("/compact auto 70% --save"),
            Ok(slash::Slash::CompactWith(slash::CompactArg::Auto(
                slash::AutoArg::Pct(70),
                true
            )))
        );
        assert!(slash::parse("/compact auto --save").is_err());
        assert!(slash::parse("/compact auto soon").is_err());
        let off = compact_auto_reply(&point(false, 60), slash::AutoArg::Off, false, None);
        assert_eq!(off.set_on, Some(false));
        assert!(
            off.line.starts_with("auto compaction off · the session stops at the window; /compact auto on turns it back on"),
            "{}",
            off.line
        );
        assert!(off.line.contains("near the window"), "{}", off.line);
    }

    #[test]
    fn compact_auto_save_writes_the_user_config_only() {
        let dir = std::env::temp_dir().join(format!("govrun-eval-ca-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        std::fs::write(
            &cfg,
            "default_model = \"m\"\n\n[ui]\nmouse = false # mine\n",
        )
        .unwrap();
        let policy = dir.join("policy.toml");
        std::fs::write(&policy, "# repo\n").unwrap();
        let r = compact_auto_reply(&point(true, 60), slash::AutoArg::Off, true, Some(&cfg));
        assert!(r.line.ends_with(" · saved to your config"), "{}", r.line);
        let r = compact_auto_reply(&point(true, 60), slash::AutoArg::Pct(70), true, Some(&cfg));
        assert!(r.line.ends_with(" · saved to your config"), "{}", r.line);
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("mouse = false # mine"), "{text}");
        let c = govrun_core::config::context_settings_from(&text).unwrap();
        assert_eq!(c.auto_compact, Some(false));
        assert_eq!(c.soft_cap_pct, Some(70));
        // A session-only change touches no file.
        let before = std::fs::read_to_string(&cfg).unwrap();
        compact_auto_reply(&point(true, 60), slash::AutoArg::On, false, Some(&cfg));
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), before);
        // The repository's policy never carries it.
        assert_eq!(std::fs::read_to_string(&policy).unwrap(), "# repo\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cost_shows_caching_and_compaction_savings_apart() {
        use govrun_core::savings::{SavingSource, SavingsLedger};
        let mut l = SavingsLedger::default();
        l.set_input_price(3.0);
        // 100k cache reads at ($3.00 - $0.30): the source's own dollars.
        l.add(SavingSource::Cache, 100_000, Some(270_000));
        // 50k tokens removed by compaction at $3.00 per million.
        l.add(SavingSource::Compaction, 50_000, None);
        let (lines, basis) = l.split_cost_lines(20_000);
        assert!(
            lines.contains(&"saved by prompt caching ≈ $0.27".to_string()),
            "{lines:#?}"
        );
        assert!(
            lines.contains(&"saved by compaction ≈ $0.13".to_string()),
            "{lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("compaction cost $0.02 (the summarizer")),
            "{lines:#?}"
        );
        // Neither source repeats as its own indented line.
        assert!(
            !lines
                .iter()
                .any(|l| l.starts_with("  prompt cache") || l.starts_with("  compaction"))
        );
        assert!(basis.contains("not counted"), "{basis}");
        // The summarizer can eat all of it, never a negative figure.
        assert_eq!(l.compaction_net(900_000), 0);
    }

    #[test]
    fn cost_prints_its_cache_line_once() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let line = cost_cache_line("cache 42%", "cache reads 412k · writes 38k · saved ≈ $0.91");
        assert_eq!(
            line.as_deref(),
            Some("cache 42% · reads 412k · writes 38k · saved ≈ $0.91")
        );
        assert_eq!(line.unwrap().matches("cache").count(), 1);
        assert_eq!(cost_cache_line("cache –", "").as_deref(), Some("cache –"));
        assert_eq!(cost_cache_line("", ""), None);
    }

    fn muted(rx: &Receiver<observer::Stamped>) -> Vec<String> {
        rx.try_iter()
            .filter_map(|(_, e)| match e {
                PaneEvent::Muted(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    fn start() -> govrun_agent::TaskStart {
        govrun_agent::TaskStart {
            task: "fix the login bug".into(),
            workspace: std::env::temp_dir(),
        }
    }

    fn cfg() -> PrecedentCfg {
        PrecedentCfg {
            enabled: true,
            max_recalled: 3,
        }
    }

    #[test]
    fn a_recall_past_its_bound_leaves_a_muted_note() {
        let (tx, rx) = observer::channel();
        let cancel = Arc::new(Mutex::new(CancellationToken::new()));
        let hook = precedent_hook_with(
            tx,
            cfg(),
            cancel,
            |_, _, _| {
                std::thread::sleep(Duration::from_secs(3));
                None
            },
            Duration::from_millis(50),
            None,
        );
        let t = Instant::now();
        assert_eq!(hook(&start()), None);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert_eq!(muted(&rx), vec!["precedent · recall skipped (timeout)"]);
    }

    #[test]
    fn a_cancelled_recall_leaves_a_muted_note() {
        let (tx, rx) = observer::channel();
        let token = CancellationToken::new();
        let cancel = Arc::new(Mutex::new(token.clone()));
        let stop = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            stop.cancel();
        });
        let hook = precedent_hook_with(
            tx,
            cfg(),
            cancel,
            |_, _, _| {
                std::thread::sleep(Duration::from_secs(3));
                None
            },
            Duration::from_secs(30),
            None,
        );
        assert_eq!(hook(&start()), None);
        assert_eq!(muted(&rx), vec!["precedent · recall skipped (cancelled)"]);
    }

    #[test]
    fn a_quick_recall_with_nothing_found_says_nothing() {
        let (tx, rx) = observer::channel();
        let cancel = Arc::new(Mutex::new(CancellationToken::new()));
        let hook = precedent_hook_with(
            tx,
            cfg(),
            cancel,
            |_, _, _| None,
            Duration::from_secs(5),
            None,
        );
        assert_eq!(hook(&start()), None);
        assert!(muted(&rx).is_empty());
    }

    #[test]
    fn a_muted_note_shows_in_the_transcript() {
        let mut s = PaneState::new(pane::PaneInfo {
            model: "m".into(),
            enforced: false,
            standalone: true,
            session: "s".into(),
            color: false,
            mascot: false,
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
        });
        s.apply(PaneEvent::Muted(
            "precedent · recall skipped (timeout)".into(),
        ));
        assert_eq!(
            s.items.last(),
            Some(&pane::Item::Muted(
                "precedent · recall skipped (timeout)".into()
            ))
        );
    }

    #[test]
    fn hosted_needs_the_launchers_variable_and_the_app_is_named_only_when_configured() {
        let var = |v: Option<&'static str>| {
            move |k: &str| v.filter(|_| k == "GOVRUN_HOSTED").map(str::to_string)
        };
        assert!(hosted_env(&var(Some("1"))));
        assert!(!hosted_env(&var(Some("0"))));
        assert!(!hosted_env(&var(None)));
        assert!(!app_configured_from(None, "", false));
        assert!(!app_configured_from(
            Some("  "),
            "[launcher]\nenabled = true\n",
            false
        ));
        assert!(app_configured_from(
            Some("http://127.0.0.1:8741"),
            "",
            false
        ));
        assert!(app_configured_from(None, "[app]\nport = 8741\n", false));
        assert!(app_configured_from(None, "", true));
    }
}

#[cfg(test)]
mod auto_count_tests {
    use super::*;

    fn flag(rule: &str) -> Event {
        Event {
            prev: None,
            id: uuid::Uuid::new_v4(),
            task_id: uuid::Uuid::nil(),
            at: chrono::Utc::now(),
            kind: EventKind::Flag {
                severity: govrun_core::Severity::Low,
                rule: rule.into(),
                what: "on".into(),
                where_to: None,
            },
        }
    }

    #[test]
    fn the_finish_flag_count_leaves_out_the_auto_approve_setting_row() {
        let events = [
            flag(govrun_govern::AUTO_APPROVE_RULE),
            flag(govrun_govern::FLOOR_RULE),
        ];
        assert_eq!(counts(&events), (0, 1));
    }
}

#[cfg(test)]
mod brief_lines_tests {
    use super::*;

    #[test]
    fn brief_lists_the_instruction_files_with_their_paths() {
        let d = tempfile::tempdir().unwrap();
        let ws = d.path().canonicalize().unwrap();
        std::fs::write(ws.join("AGENTS.md"), "Prefer small diffs.\n").unwrap();
        let lines = brief_lines(&ws);
        assert!(lines[0].starts_with("no brief yet"), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.starts_with("AGENTS.md · ")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("Prefer small diffs.")));
        // `[brief] also = []` lists none.
        std::fs::create_dir_all(ws.join(".govrun")).unwrap();
        std::fs::write(ws.join(crate::setup::POLICY_FILE), "[brief]\nalso = []\n").unwrap();
        assert_eq!(brief_lines(&ws).len(), 1);
    }
}

#[cfg(test)]
mod roots_tests {
    use super::roots_lines;

    #[test]
    fn roots_lists_the_workspace_the_grants_and_forgets_them() {
        let ws = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let fence = govrun_tools::Fence::new(ws.path()).unwrap();
        let lines = roots_lines(ws.path(), Some(&fence), false);
        assert!(lines[0].starts_with("workspace · "));
        assert!(lines.iter().any(|l| l.starts_with("no session grants")));
        let g = other.path().canonicalize().unwrap();
        fence.grant(g.clone());
        let lines = roots_lines(ws.path(), Some(&fence), false);
        assert!(
            lines
                .iter()
                .any(|l| l == &format!("· read · {} · this session only", g.display()))
        );
        let lines = roots_lines(ws.path(), Some(&fence), true);
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("1 session grant dropped"))
        );
        assert!(fence.grants().is_empty());
        // Site grants are listed and forgotten the same way.
        fence.web().grant("docs.example.org");
        let lines = roots_lines(ws.path(), Some(&fence), false);
        assert!(
            lines
                .iter()
                .any(|l| l == "· web · docs.example.org · this session only"),
            "{lines:?}"
        );
        let lines = roots_lines(ws.path(), Some(&fence), true);
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("1 session grant dropped"))
        );
        assert!(fence.web().hosts().is_empty());
    }
}
