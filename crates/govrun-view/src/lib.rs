//! The governed view: one full-screen screen laid out like the SecureVector
//! app's Agent Terminals page. A rail of agents on the left, the focused
//! agent's terminal in the middle, a watch feed of its audit events, and a
//! one-row header and footer.
//!
//! Two modes. GovRun mode (the default): plain keys drive the view (`n`
//! new agent, `s` split, `q` quit, ...) and never reach an agent. Terminal
//! mode (`Enter`, or a click in a pane): every key goes to the focused
//! agent, and only Ctrl-G comes back. The mouse clicks, highlights and
//! scrolls in both.

mod app;
mod git;
pub mod history;
mod hit;
mod keys;
pub mod layout;
mod model;
mod owned;
mod render;
mod term;
#[cfg(test)]
pub(crate) mod test_support;
pub mod theme;

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event;
use govrun_app::Connection;
use govrun_audit::LocalAudit;
use govrun_engines::Detected;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;

pub use layout::{FLOOR_COLS, FLOOR_ROWS, MIN_COLS, MIN_ROWS, fits};
pub use model::{
    AUTO_APPROVE_RULE, AUTO_RULE, FLOOR_RULE, Flag, FloorRow, TaskState, ViewTask, floor_row,
};
/// For the binary's end-to-end tests, which drive it in a terminal.
#[doc(hidden)]
pub use {portable_pty, vt100};

use app::App;

/// The exit code after Ctrl-C twice (the shell's code for an interrupt),
/// on every path: in the harness's tile or on the rail. `q` and `/quit`
/// exit 0.
pub const CTRL_C_EXIT: i32 = 130;

/// Redraws happen at most this often (30 fps).
const FRAME: Duration = Duration::from_millis(33);
/// How often the audit files of changing tasks are read.
const AUDIT_POLL: Duration = Duration::from_millis(250);
/// How often the audit directory is listed for tasks started elsewhere.
const DISCOVER_EVERY: Duration = Duration::from_secs(2);
/// How long quitting waits for stopped tasks to record their finish: the
/// stop sequence (SIGHUP, SIGTERM, SIGKILL, 2 s apart) plus the finish.
const QUIT_WAIT: Duration = Duration::from_secs(8);

/// Set to `1` on a native harness this view launches with `--auto`: the
/// harness turns auto-approve on for its run, only beside
/// [`HOSTED_HINT_ENV`] (the launcher's own marker). Never inherited.
pub use govrun_engines::launch::AUTO_APPROVE_ENV;

/// What the view needs from the launcher: the same startup results the
/// plain path uses.
pub struct ViewContext {
    pub version: String,
    pub connection: Connection,
    /// The live link to the app (retries discovery while none answers);
    /// `None` keeps `connection` as it is.
    pub link: Option<govrun_app::AppLink>,
    pub detected: Vec<Detected>,
    pub cwd: PathBuf,
    /// `<data_local_dir>/govrun`.
    pub data_dir: PathBuf,
    pub govrun_bin: PathBuf,
    pub audit: LocalAudit,
    /// Colour allowed (`NO_COLOR` unset and a terminal).
    pub color: bool,
    /// The native harness runs enforced (`--enforce`, or the policy's
    /// `enforce = true`); other engines ignore it.
    pub enforce: bool,
    /// `--auto`: the native harness this view launches runs with
    /// auto-approve on (passed as [`AUTO_APPROVE_ENV`]); other engines
    /// ignore it.
    pub auto_approve: bool,
    /// `--manual`: the native harness this view launches answers every
    /// ask itself ([`AUTO_APPROVE_ENV`] `0`); beats `auto_approve`.
    pub manual_approve: bool,
    /// How the view was opened: plain `govrun` or `govrun launch`.
    pub opened: Opened,
    /// The other engines (claude-code, codex, gemini, opencode) are on
    /// (`[launcher] enabled`, or `GOVRUN_LAUNCHER=1`); off, the form's
    /// engine row offers the native harness alone.
    pub other_engines: bool,
    /// `govrun launch --no-auto` (or [`NO_AUTO_ENV`]): open on the
    /// new-agent form instead of starting the harness.
    pub no_auto: bool,
    /// `[launcher] governance = "open"`: the governance column starts
    /// open. Default (false): collapsed to the header strip.
    pub governance_open: bool,
    /// `[launcher] rail_width`: the rail's width the user chose (`None`,
    /// the terminal's default; see [`layout::resolve_widths`]).
    pub rail_width: Option<u16>,
    /// `[launcher] governance_width`: the governance column's.
    pub governance_width: Option<u16>,
    /// Saves the two widths once the user changed them (a drag of a rule
    /// released, `[` or `]`, a double-click back to the default): `None`
    /// for a width at its default. `None` here: never saved (tests).
    pub save_widths: Option<fn(Option<u16>, Option<u16>)>,
    /// A launcher grown from a harness: that harness's `/launcher off`
    /// asks, each with where to answer (true: this launcher lets go of
    /// the terminal and closes). `None` everywhere else.
    pub release: Option<ReleaseRequests>,
}

impl ViewContext {
    /// The link to the app: the live one, else `connection` as it is.
    pub fn app_link(&self) -> govrun_app::AppLink {
        self.link
            .clone()
            .unwrap_or_else(|| govrun_app::AppLink::fixed(self.connection.clone()))
    }
}

/// `/launcher off` from the session a launcher grew from: each request
/// carries where to answer it.
pub type ReleaseRequests = std::sync::mpsc::Receiver<std::sync::mpsc::Sender<bool>>;

/// How the view was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Opened {
    /// `govrun launch`: the header says `launcher`, and without an agent
    /// to launch the form opens.
    #[default]
    Launch,
    /// Plain `govrun`: the native harness runs in the only tile with the
    /// keyboard inside it, and when it ends (with no other agent here)
    /// the view closes and prints the harness's own exit lines.
    Harness,
}

/// The variable a native-harness tile gets when the governance column
/// shows beside it: the harness then draws one status line and a compact
/// welcome, since the column carries context, cost and the tool calls;
/// its drawer still opens on `g`.
pub const HOSTED_ENV: &str = "GOVRUN_HOSTED";

/// The variable every native harness the launcher hosts gets, so the
/// harness can say (on its welcome) that other engines run from the
/// launcher's rail. The harness side reads it later (govrun-native).
pub const HOSTED_HINT_ENV: &str = "GOVRUN_HOSTED_HINT";

/// Set (to anything) to open the launcher on the new-agent form instead
/// of the harness: the old first screen, for tests and scripted drives
/// that fill the form.
pub const NO_AUTO_ENV: &str = "GOVRUN_NO_AUTO";

/// An agent to launch when the view opens.
pub struct LaunchSpec {
    pub detected: Detected,
    pub model: String,
    pub prompt: Option<String>,
    /// The agent's name (`--name`); `None` takes the default from the
    /// prompt or the workspace.
    pub name: Option<String>,
    /// More native-harness flags (`--effort=high`, `--resume=<id>`), put
    /// before the prompt; ignored for other engines.
    pub args: Vec<String>,
    /// No model can run yet (no key in the shell): the native harness
    /// runs in the tile as its own screen, so its setup card opens there;
    /// the view records no start of its own. When the card saves the
    /// choice and the harness ends, the view prints the card's saved line
    /// once and exits 0. Ignored for other engines.
    pub setup: bool,
}

/// The session a harness grew from, in this terminal: plain `govrun`,
/// then `n n` or `/launcher` on a terminal of at least [`FLOOR_COLS`] x
/// [`FLOOR_ROWS`]. The launcher opens with it as the first tile.
///
/// The harness has already been told which screen is the first: the
/// launcher vouched for its tile with the token the harness handed it
/// (never through this struct, the environment or argv).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopt {
    /// The session's task id.
    pub task: uuid::Uuid,
}

impl Adopt {
    /// The session to host, from the variable the harness set on this
    /// launcher ([`govrun_engines::screens::GROW_TASK_ENV`], not a
    /// secret); `None` unless it is a task id.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Option<Adopt> {
        let task = var(govrun_engines::screens::GROW_TASK_ENV)?;
        let task = uuid::Uuid::parse_str(task.trim()).ok()?;
        Some(Adopt { task })
    }
}

/// Why the view did not run.
#[derive(Debug)]
pub enum ViewError {
    /// The terminal is under the view's floor ([`FLOOR_COLS`] x
    /// [`FLOOR_ROWS`]); the caller runs the harness alone.
    TooSmall {
        cols: u16,
        rows: u16,
    },
    /// The initial task could not be launched.
    Launch(String),
    Io(std::io::Error),
}

/// The muted line the harness shows under its welcome when it runs alone
/// because the terminal is under the view's floor.
pub fn too_small_note(cols: u16, rows: u16) -> String {
    format!(
        "window {cols}x{rows} · the full view needs {FLOOR_COLS}x{FLOOR_ROWS} · showing the harness alone"
    )
}

impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ViewError::TooSmall { cols, rows } => write!(
                f,
                "terminal is {cols}x{rows}; the view needs at least {FLOOR_COLS}x{FLOOR_ROWS}"
            ),
            ViewError::Launch(e) => write!(f, "{e}"),
            ViewError::Io(e) => write!(f, "terminal: {e}"),
        }
    }
}

impl std::error::Error for ViewError {}

impl From<std::io::Error> for ViewError {
    fn from(e: std::io::Error) -> ViewError {
        ViewError::Io(e)
    }
}

/// Checks the size a view would run in, before anything is launched.
pub fn check_size(cols: u16, rows: u16) -> Result<(), ViewError> {
    if fits(cols, rows) {
        Ok(())
    } else {
        Err(ViewError::TooSmall { cols, rows })
    }
}

/// Runs the view until the user quits. With `initial`, that agent is
/// launched first and focused, in GovRun mode after `govrun launch` and
/// typing into it after plain `govrun` ([`Opened::Harness`]); without, the
/// new-agent form opens. Returns
/// the initial task's exit code (0 when there was none or it still ran;
/// [`CTRL_C_EXIT`] after Ctrl-C twice; 0 after `q`).
/// Returns [`ViewError::TooSmall`] without touching the terminal when it is
/// under the floor ([`FLOOR_COLS`] x [`FLOOR_ROWS`]).
pub fn run(ctx: ViewContext, initial: Option<LaunchSpec>) -> Result<i32, ViewError> {
    let (cols, rows) = crossterm::terminal::size()?;
    check_size(cols, rows)?;
    // The first agent's pane: under the tab strip, beside the governance
    // column where it fits. Decided before the pane is sized, so the
    // auto-started harness starts at its tile's own size.
    let auto = auto_start(&ctx);
    let native_first = initial
        .as_ref()
        .map_or(auto, |s| s.detected.id == govrun_core::EngineId::Native);
    let pane = first_pane_with(cols, rows, native_first, ctx_widths(&ctx));

    term::set_exit_log_dir(ctx.audit.dir());
    let mut app = App::new(ctx, pane);
    app.set_terminal_size(cols, rows);
    // Sockets left by harnesses that died without removing theirs.
    if let Some(dir) = &app.socket_dir {
        let _ = govrun_engines::screens::sweep(dir);
    }
    app.discover();
    let initial_id = start_with(&mut app, initial, auto)?;
    run_loop(app, initial_id)
}

/// Runs the view on the terminal a harness just let go of, with that
/// harness's running session as the first tile ([`App::adopt`]), the
/// keyboard inside it. The view closes when the session ends with no other
/// agent here, as after plain `govrun`; the harness prints the session's
/// exit lines once the view has closed. Returns 0, or [`CTRL_C_EXIT`]
/// after Ctrl-C twice.
pub fn run_grown(ctx: ViewContext, adopt: Adopt) -> Result<i32, ViewError> {
    let (cols, rows) = crossterm::terminal::size()?;
    check_size(cols, rows)?;
    let pane = first_pane_with(cols, rows, true, ctx_widths(&ctx));
    term::set_exit_log_dir(ctx.audit.dir());
    let mut app = App::new(ctx, pane);
    app.set_terminal_size(cols, rows);
    if let Some(dir) = &app.socket_dir {
        let _ = govrun_engines::screens::sweep(dir);
    }
    app.discover();
    start_grown(&mut app, &adopt)?;
    run_loop(app, None)
}

/// The grown-from session in the focused tile, typed into.
fn start_grown(app: &mut App, adopt: &Adopt) -> Result<uuid::Uuid, ViewError> {
    let id = app.adopt(adopt).map_err(ViewError::Launch)?;
    app.home_task = Some(id);
    app.type_into_focused();
    Ok(id)
}

/// True when the view opens on the harness: no `--no-auto` and no
/// [`NO_AUTO_ENV`].
fn auto_start(ctx: &ViewContext) -> bool {
    !ctx.no_auto && !no_auto_from(|k| std::env::var(k).ok())
}

/// True when [`NO_AUTO_ENV`] is `1` (the same rule as
/// `GOVRUN_REDUCED_MOTION`): `0` or anything else starts the harness.
pub fn no_auto_from(env: impl Fn(&str) -> Option<String>) -> bool {
    env(NO_AUTO_ENV).is_some_and(|v| v.trim() == "1")
}

/// The first agent's pane (rows, cols) on a `cols` x `rows` terminal:
/// beside the native harness the rail makes way as it will on the first
/// frame.
pub fn first_pane(cols: u16, rows: u16, native_first: bool) -> (u16, u16) {
    first_pane_with(cols, rows, native_first, layout::Widths::default())
}

/// The rail and column widths `ctx` carries (`[launcher]`).
fn ctx_widths(ctx: &ViewContext) -> layout::Widths {
    layout::Widths {
        rail: ctx.rail_width.map(layout::clamp_rail),
        column: ctx.governance_width.map(layout::clamp_column),
        native: false,
    }
}

/// [`first_pane`] with the user's rail and column widths.
pub fn first_pane_with(
    cols: u16,
    rows: u16,
    native_first: bool,
    widths: layout::Widths,
) -> (u16, u16) {
    let widths = layout::Widths {
        native: native_first,
        ..widths
    };
    let rail = if native_first {
        layout::rail_beside_native_with(cols, widths)
    } else {
        layout::Rail::Full
    };
    let first = layout::LayoutOpts {
        // The strip lists the agents only where the rail is hidden.
        strip: rail == layout::Rail::Hidden,
        column: true,
        rail,
        inspector: if native_first {
            layout::Inspector::Hidden
        } else {
            layout::Inspector::Collapsed
        },
        widths,
        ..layout::LayoutOpts::default()
    };
    layout::compute(Rect::new(0, 0, cols, rows), first)
        .and_then(|l| l.pane_inner(0))
        .map(|r| (r.height, r.width))
        .unwrap_or((rows, cols))
}

/// The event loop and the closing lines, once the first screen is up.
fn run_loop(mut app: App, initial_id: Option<uuid::Uuid>) -> Result<i32, ViewError> {
    let guard = term::TerminalGuard::enter()?;
    let result = event_loop(&mut app);
    // A width change still waiting for its save is saved now.
    if let Some((rail, column)) = app.take_width_change()
        && let Some(save) = app.ctx.save_widths
    {
        save(rail, column);
    }
    if let Err(e) = &result {
        term::log_exit(&format!("error: {e}"));
    } else if !owned::pending_ids().is_empty() {
        // The quit wait ran out before every task recorded its finish.
        term::log_exit("quit: agents still running after the wait");
    }
    // Tiles still running (the quit wait ran out, or the loop failed: its
    // terminal gone) end with the launcher, never orphaned.
    owned::stop_live(owned::LIVE_GRACE);
    // Tasks that have not recorded their finish by now (the quit wait ran
    // out, or the loop failed) get a local TaskFinished with no exit code.
    owned::finalize_pending();
    drop(guard);
    // Read the finishes just recorded, so the closing lines say why each
    // task ended.
    app.poll_audits();

    // After a hang-up stdout may be gone: the closing lines are best
    // effort and never panic.
    {
        let mut out = std::io::stdout().lock();
        let mut lines = if app.harness_ended_alone {
            app.harness_exit_lines()
        } else {
            app.closing_lines()
        };
        govrun_core::sign_off(govrun_tui::EXIT_BRAND, &mut lines);
        for line in lines {
            if writeln!(out, "{line}").is_err() {
                break;
            }
        }
        let _ = out.flush();
    }
    result?;
    Ok(exit_code_for(&app, initial_id))
}

/// The view's exit code: after Ctrl-C twice, the code of the harness the
/// keys went to when it ended on them (0 while no turn ran, so an idle
/// session is `completed`; [`CTRL_C_EXIT`] when a turn was cut), else
/// [`CTRL_C_EXIT`]; 0 when `q` closed it (stopping the agents it ran);
/// the harness's own code when it ended on its own under plain `govrun`
/// (0 for `/quit`, and for the setup card's save); else 0.
///
/// It is never the 129 of an agent the view stopped with signals: `x`
/// (or a quit's escalation) ends the view with 0, and `q` confirmed
/// during a turn exits 130 as Ctrl-C twice does, since the harness got
/// the same keys.
fn exit_code_for(app: &App, initial_id: Option<uuid::Uuid>) -> i32 {
    let signalled = |id: uuid::Uuid| app.tasks.iter().any(|t| t.id == id && t.stopped_by_user);
    // The code the harness ended with on the view's Ctrl-C twice (a quit,
    // or `x`): 0 when idle, 130 when a turn was cut.
    let keys_code = |id: uuid::Uuid| {
        app.exit_code_of(id)
            .filter(|_| app.quit_keys_sent_to(id) && !signalled(id))
    };
    if app.quit_by_ctrl_c {
        if let Some(code) = initial_id.and_then(keys_code) {
            return code;
        }
        return CTRL_C_EXIT;
    }
    match initial_id {
        Some(id) if app.stopped_by_quit(id) => match keys_code(id) {
            Some(CTRL_C_EXIT) => CTRL_C_EXIT,
            _ => 0,
        },
        Some(_) if app.setup_saved_line().is_some() => 0,
        Some(id) if signalled(id) => 0,
        Some(id) => app.exit_code_of(id).unwrap_or(0),
        None => 0,
    }
}

/// Opens the view's first screen: `initial` launched and focused (typed
/// into after plain `govrun`); without one the harness itself (the
/// harness is the product, the launcher its window),
/// unless [`NO_AUTO_ENV`] asks for the new-agent form. Returns the
/// launched agent's id.
#[cfg_attr(any(not(test), windows), allow(dead_code))]
fn start(app: &mut App, initial: Option<LaunchSpec>) -> Result<Option<uuid::Uuid>, ViewError> {
    let auto = auto_start(&app.ctx);
    start_with(app, initial, auto)
}

/// The native harness as the launcher opens it: in the launcher's
/// folder, its model left to the harness (its config and keys decide; no
/// usable model shows the harness's own not-ready card in the tile,
/// never another engine).
pub fn harness_spec() -> LaunchSpec {
    LaunchSpec {
        detected: Detected {
            id: govrun_core::EngineId::Native,
            path: std::path::PathBuf::new(),
            version: None,
        },
        model: String::new(),
        prompt: None,
        name: None,
        args: Vec::new(),
        setup: true,
    }
}

/// [`start`] with `auto` given: with no `initial` and no agent of this
/// window running, `auto` starts the harness in the focused tile with
/// the keyboard inside it; else the form opens as before.
fn start_with(
    app: &mut App,
    initial: Option<LaunchSpec>,
    auto: bool,
) -> Result<Option<uuid::Uuid>, ViewError> {
    let running_here = app.tasks.iter().any(|t| t.owned.is_some() && t.is_live());
    if initial.is_none() && auto && !running_here {
        let id = app.launch(harness_spec()).map_err(ViewError::Launch)?;
        app.home_task = Some(id);
        app.type_into_focused();
        return Ok(Some(id));
    }
    match initial {
        Some(spec) => {
            // The native harness shows an input box: the keys go to it,
            // however the view was opened. Another engine starts in
            // GovRun mode after `govrun launch`.
            let native = spec.detected.id == govrun_core::EngineId::Native;
            let id = app.launch(spec).map_err(ViewError::Launch)?;
            app.home_task = Some(id);
            if app.ctx.opened == Opened::Harness || native {
                // The keyboard is inside the tile: typing reaches the
                // harness at once.
                app.type_into_focused();
            }
            Ok(Some(id))
        }
        None => {
            app.open_form();
            Ok(None)
        }
    }
}

fn event_loop(app: &mut App) -> Result<(), ViewError> {
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    terminal.clear()?;
    let long_ago = Instant::now() - DISCOVER_EVERY;
    let mut last_draw = long_ago;
    let mut last_poll = long_ago;
    let mut last_discover = Instant::now();
    let mut quit_at: Option<Instant> = None;
    let mut rail_shape = Vec::new();
    let opened = Instant::now();

    loop {
        // The home Guardian is still (motion only for the
        // thinking dots and the Warden's turn on an ask): no idle timer.
        if last_poll.elapsed() >= AUDIT_POLL {
            last_poll = Instant::now();
            if app.poll_audits() {
                app.mark_dirty();
            }
        }
        if app.refresh_owned() {
            app.mark_dirty();
        }
        // Plain `govrun`: the harness's own quit closes the view.
        if !app.quit && app.home_harness_ended() {
            app.harness_ended_alone = true;
            app.quit = true;
        }
        // `govrun launch`: a setup card that saved starts the harness again.
        if !app.quit && app.relaunch_after_setup() {
            app.mark_dirty();
        }
        // A harness that ignored `x`'s Ctrl-C twice is stopped the plain
        // way.
        if app.escalate_stops(Instant::now()) {
            app.mark_dirty();
        }
        // The waiting dots: a repaint per frame while a call is in
        // flight, none while idle.
        if app.advance_wait_tick(opened.elapsed()) {
            app.mark_dirty();
        }
        // The rail or the column resized (a drag released, `[`, `]`):
        // kept in the user config for the next launcher, once the changes
        // have settled.
        if let Some((rail, column)) = app.take_width_change_at(Instant::now())
            && let Some(save) = app.ctx.save_widths
        {
            save(rail, column);
        }
        // `/launcher off` from the session this launcher grew from.
        if app.poll_release() {
            app.mark_dirty();
        }
        // The first Ctrl-C's hint goes once its window has passed.
        if app.expire_ctrl_c(Instant::now()) {
            app.mark_dirty();
        }
        if last_discover.elapsed() >= DISCOVER_EVERY {
            last_discover = Instant::now();
            app.discover();
            // `screens: 2` in the governance column.
            app.refresh_screens();
        }

        if app.quit {
            let started = *quit_at.get_or_insert_with(Instant::now);
            if app.all_finished() || started.elapsed() >= QUIT_WAIT {
                return Ok(());
            }
            // A harness that ignored its Ctrl-C twice is stopped the
            // plain way.
            if started.elapsed() >= app::QUIT_KEYS_WAIT && app.escalate_quit() {
                app.mark_dirty();
            }
        }

        if last_draw.elapsed() >= FRAME
            && app.dirty.swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            paint(&mut terminal, app, &mut rail_shape)?;
            last_draw = Instant::now();
        }

        let wait = FRAME
            .saturating_sub(last_draw.elapsed())
            .max(Duration::from_millis(5));
        if event::poll(wait)? {
            let mut mouse = false;
            loop {
                let ev = event::read()?;
                mouse |= matches!(ev, event::Event::Mouse(_));
                app.on_event(ev);
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
            // A click, a wheel notch or a hover repaints at once, in this
            // iteration: the frame never waits for the next tick.
            if mouse && app.dirty.swap(false, std::sync::atomic::Ordering::AcqRel) {
                paint(&mut terminal, app, &mut rail_shape)?;
                last_draw = Instant::now();
            }
        }
    }
}

/// Draws one whole frame. When cards moved between rail sections the
/// screen is cleared first and the full frame follows in the same call,
/// so a clear never stands alone on screen until the next tick: a
/// terminal that drew any cell differently from the diff's idea of it (a
/// glyph width it disagrees on) is reset, and no stale row survives.
fn paint<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    rail_shape: &mut Vec<(uuid::Uuid, u8)>,
) -> std::io::Result<()> {
    let size = terminal.size()?;
    if let Some(l) = layout::compute(
        Rect::new(0, 0, size.width, size.height),
        app.layout_opts_at(size.width),
    ) {
        app.resize_panes(&l);
    }
    let shape = app.rail_signature();
    if shape != *rail_shape {
        terminal.clear()?;
        *rail_shape = shape;
    }
    term::set_title(&app.title_subject());
    terminal.draw(|f| render::draw(f, app))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TaskState;
    use govrun_core::EngineId;

    #[cfg(unix)]
    fn native(prompt: Option<&str>, args: &[&str]) -> LaunchSpec {
        LaunchSpec {
            detected: Detected {
                id: EngineId::Native,
                path: PathBuf::new(),
                version: None,
            },
            model: govrun_core::NATIVE_DEFAULT_MODEL.to_string(),
            prompt: prompt.map(str::to_string),
            name: None,
            args: args.iter().map(|a| a.to_string()).collect(),
            setup: false,
        }
    }

    fn app_at(opened: Opened, cols: u16, rows: u16) -> App {
        let mut ctx = test_support::context();
        ctx.opened = opened;
        let mut app = App::new(ctx, (rows, cols));
        app.set_terminal_size(cols, rows);
        app
    }

    /// A live native-harness agent alone in the only tile.
    fn lone_native(app: &mut App) -> uuid::Uuid {
        let mut t = ViewTask::from_audit(uuid::Uuid::new_v4(), PathBuf::from("/tmp/x.jsonl"));
        t.engine = EngineId::Native;
        t.name = "fix login".into();
        t.state = TaskState::Running {
            since: Instant::now(),
        };
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id)];
        app.focus = 0;
        app.selected = Some(id);
        id
    }

    #[cfg(unix)]
    fn env_of(app: &App, name: &str) -> Option<String> {
        app.last_launch
            .as_ref()?
            .env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    fn rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use ratatui::backend::TestBackend;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| render::draw(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn plain_govrun_launches_the_harness_with_the_keyboard_inside_its_tile() {
        let mut app = app_at(Opened::Harness, 140, 44);
        let id = start(&mut app, Some(native(None, &["--effort=high"])))
            .unwrap()
            .expect("launched");
        assert_eq!(app.home_task, Some(id));
        assert!(app.form.is_none(), "no form on start");
        assert_eq!(app.tiles, vec![Some(id)]);
        assert!(app.typing, "typing goes to the harness at once");
        let t = &app.tasks[0];
        assert_eq!(t.engine, EngineId::Native);
        // No prompt: named after the folder.
        let folder = app.ctx.cwd.file_name().unwrap().to_string_lossy();
        assert_eq!(t.name, folder);
        let argv = &app.last_launch.as_ref().unwrap().argv;
        assert_eq!(argv[1..3], ["harness".to_string(), "--child".to_string()]);
        assert!(argv.contains(&"--effort=high".to_string()), "{argv:?}");
        assert!(!argv.contains(&"--".to_string()), "no prompt: {argv:?}");
        app.stop_all();

        // A prompt goes after the flags, as the first task, and names it.
        let mut app = app_at(Opened::Harness, 140, 44);
        start(
            &mut app,
            Some(native(Some("fix the login bug"), &["--resume=a1b2"])),
        )
        .unwrap();
        let argv = &app.last_launch.as_ref().unwrap().argv;
        let dash = argv.iter().position(|a| a == "--").expect("--");
        let resume = argv.iter().position(|a| a == "--resume=a1b2").unwrap();
        assert!(resume < dash, "{argv:?}");
        assert_eq!(argv[dash + 1], "fix the login bug");
        assert_eq!(app.tasks[0].name, "fix the login bug");
        app.stop_all();

        // `govrun launch` with the native harness: the keys are inside
        // it too, since its input box is on screen.
        let mut app = app_at(Opened::Launch, 140, 44);
        start(&mut app, Some(native(None, &[]))).unwrap();
        assert!(app.typing);
        app.stop_all();
        // With auto off (`GOVRUN_NO_AUTO`), launch alone opens the form.
        let mut app = app_at(Opened::Launch, 140, 44);
        assert_eq!(start_with(&mut app, None, false).unwrap(), None);
        assert!(app.form.is_some(), "launch alone opens the form");
        assert!(app.tasks.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_opens_on_the_harness_running_with_the_keys_inside() {
        let mut app = app_at(Opened::Launch, 140, 44);
        let id = start_with(&mut app, None, true).unwrap().expect("harness");
        let t = app.tasks.iter().find(|t| t.id == id).unwrap();
        assert_eq!(t.engine, EngineId::Native, "never another engine");
        assert!(t.setup, "its model is the harness's to pick");
        assert!(app.form.is_none());
        assert!(app.typing, "typing goes to the harness");
        assert_eq!(app.home_task, Some(id));
        assert_eq!(app.tiles, vec![Some(id)]);
        // The launcher's hint for the harness, in the launcher's folder.
        assert_eq!(env_of(&app, HOSTED_HINT_ENV).as_deref(), Some("1"));
        assert_eq!(app.git_dir_of(t), app.ctx.cwd);
        // No `--model`: the harness's saved choice decides, never the
        // engines crate's default.
        let argv = &app.last_launch.as_ref().unwrap().argv;
        assert!(!argv.iter().any(|a| a.starts_with("--model")), "{argv:?}");
        app.stop_all();
        assert_eq!(NO_AUTO_ENV, "GOVRUN_NO_AUTO");
        // `GOVRUN_NO_AUTO` counts only as `1`.
        assert!(no_auto_from(|_| Some("1".into())));
        assert!(!no_auto_from(|_| Some("0".into())));
        assert!(!no_auto_from(|_| None));
        // `--no-auto` in the context: the form.
        let mut app = app_at(Opened::Launch, 140, 44);
        app.ctx.no_auto = true;
        assert_eq!(start(&mut app, None).unwrap(), None);
        assert!(app.form.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn the_auto_started_harness_opens_at_its_tiles_size() {
        for (cols, rows_n) in [(120u16, 30u16), (180, 45)] {
            let pane = first_pane(cols, rows_n, true);
            let mut ctx = test_support::context();
            ctx.opened = Opened::Launch;
            let mut app = App::new(ctx, pane);
            app.set_terminal_size(cols, rows_n);
            start_with(&mut app, None, true).unwrap().unwrap();
            let screen = app.tasks[0].screen.clone().unwrap();
            let opened_at = screen.lock().unwrap().screen().size();
            rows(&mut app, cols, rows_n);
            let (_, r) = app.pane_rects[0];
            assert_eq!(opened_at, (r.height, r.width), "{cols}x{rows_n}");
            app.stop_all();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_setup_card_starts_the_harness_again_under_launch() {
        let mut app = app_at(Opened::Launch, 140, 44);
        let old = start_with(&mut app, None, true).unwrap().unwrap();
        app.stop_all();
        let i = app.tasks.iter().position(|t| t.id == old).unwrap();
        app.tasks[i].state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        let parser = std::sync::Arc::new(std::sync::Mutex::new(vt100::Parser::new(10, 120, 0)));
        parser
            .lock()
            .unwrap()
            .process(b"saved to .govrun/policy.toml\r\n");
        app.tasks[i].screen = Some(parser);
        assert!(app.relaunch_after_setup());
        let new = app.home_task.unwrap();
        assert_ne!(new, old);
        assert!(!app.tasks.iter().any(|t| t.id == old), "the card leaves");
        assert_eq!(app.tiles, vec![Some(new)], "the same tile");
        assert!(app.typing);
        assert_eq!(app.message.as_deref(), Some("saved to .govrun/policy.toml"));
        // A relaunch that fails keeps the card's task (its saved line is
        // still printed) and is never retried.
        app.stop_all();
        let mut bad = app_at(Opened::Launch, 140, 44);
        let card = start_with(&mut bad, None, true).unwrap().unwrap();
        bad.stop_all();
        let j = bad.tasks.iter().position(|t| t.id == card).unwrap();
        bad.tasks[j].state = TaskState::Finished {
            exit_code: Some(0),
            at: chrono::Utc::now(),
        };
        let parser = std::sync::Arc::new(std::sync::Mutex::new(vt100::Parser::new(10, 120, 0)));
        parser.lock().unwrap().process(b"saved to x\r\n");
        bad.tasks[j].screen = Some(parser);
        bad.ctx.govrun_bin = PathBuf::from("/nonexistent/govrun");
        bad.ctx.cwd = PathBuf::from("/nonexistent/dir");
        let relaunched = bad.relaunch_after_setup();
        assert!(!relaunched, "a missing binary and folder cannot start");
        {
            assert!(bad.tasks.iter().any(|t| t.id == card));
            assert_eq!(bad.tiles, vec![Some(card)]);
            assert_eq!(bad.harness_exit_lines(), vec!["saved to x".to_string()]);
            assert!(!bad.relaunch_after_setup(), "never retried");
        }
        bad.stop_all();
        // Plain `govrun` keeps closing the view instead.
        let mut plain = app_at(Opened::Harness, 140, 44);
        assert!(!plain.relaunch_after_setup());
        app.stop_all();
    }

    #[cfg(unix)]
    #[test]
    fn a_native_tile_is_always_hosted_whatever_the_column_does() {
        for (cols, column_on) in [
            (140, true),
            (120, true),
            (119, true),
            (100, true),
            (140, false),
        ] {
            let mut app = app_at(Opened::Harness, cols, 40);
            app.column_on = column_on;
            start(&mut app, Some(native(None, &[]))).unwrap();
            assert_eq!(
                env_of(&app, HOSTED_ENV).as_deref(),
                Some("1"),
                "{cols} columns, column {column_on}"
            );
            app.stop_all();
        }
        assert_eq!(HOSTED_ENV, "GOVRUN_HOSTED");
    }

    #[test]
    fn a_native_tile_hides_the_rail_and_keeps_its_width_with_more_agents() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use layout::Rail;
        for opened in [Opened::Harness, Opened::Launch] {
            let mut app = app_at(opened, 120, 40);
            lone_native(&mut app);
            assert!(app.native_tiled());
            // The full rail would leave the tile under 84 columns beside
            // the column at every width below 162: no rail, the strip
            // lists the agents. Without the column (under 120) the full
            // rail fits from 117 columns.
            for cols in [100u16, 116, 120, 140, 160] {
                assert_eq!(app.layout_opts_at(cols).rail, Rail::Hidden, "{cols}");
            }
            assert_eq!(app.layout_opts_at(117).rail, Rail::Full);
            assert_eq!(app.layout_opts_at(162).rail, Rail::Full);
            // The column keeps its width from 120 up, and is gone below.
            assert!(app.column_shown(120) && !app.column_shown(119));
            let l = layout::compute(Rect::new(0, 0, 120, 40), app.layout_opts_at(120)).unwrap();
            assert_eq!(l.panes[0].x, 0);
            assert!(l.panes[0].width >= layout::NATIVE_TILE_COLS);
            assert_eq!(l.column.unwrap().width, layout::COLUMN_WIDTH);
            assert!(
                l.inspector.is_none(),
                "no row under the tile beside the column"
            );
            let l = layout::compute(Rect::new(0, 0, 100, 30), app.layout_opts_at(100)).unwrap();
            assert_eq!((l.panes[0].x, l.panes[0].width), (0, 100));
            assert!(l.column.is_none());
        }
        // Drawn at 120: the tile starts at the left edge, no stray glyph
        // before the strip, no cards.
        let mut app = app_at(Opened::Harness, 120, 40);
        lone_native(&mut app);
        let r = rows(&mut app, 120, 40);
        assert!(r[1].starts_with(" ● fix login"), "{:?}", r[1]);
        assert!(!r.iter().any(|l| l.contains("Agents")), "no cards");
        assert!(r[3].starts_with(" ╭─ ● fix login"), "{:?}", r[3]);
        assert!(!r.iter().any(|l| l.contains('▎')), "no focus bar glyph");
        let r = rows(&mut app, 100, 30);
        assert!(r[3].starts_with(" ╭─ ● fix login"), "{:?}", r[3]);

        // A second running agent never shrinks the tile: the rail stays
        // hidden, the strip lists the other agent, and it is never tiled
        // beside the harness.
        let mut app = app_at(Opened::Harness, 120, 40);
        let first = lone_native(&mut app);
        let mut other = ViewTask::from_audit(uuid::Uuid::new_v4(), PathBuf::from("/tmp/y.jsonl"));
        other.name = "second".into();
        other.state = TaskState::Running {
            since: Instant::now(),
        };
        let second = other.id;
        app.tasks.push(other);
        assert!(app.native_tiled());
        assert_eq!(app.layout_opts_at(120).rail, Rail::Hidden);
        assert!(!app.room_for_tiles(2), "no split beside the harness");
        let r = rows(&mut app, 120, 40);
        assert!(
            r[1].contains("fix login") && r[1].contains("second"),
            "{:?}",
            r[1]
        );
        assert!(
            r.iter().any(|l| l.contains("╭─ ● fix login")),
            "one tile at a time"
        );
        assert!(!r.iter().any(|l| l.contains("╭─ ● second")));
        // `↓` picks the other agent into the tile, `↑` comes back.
        app.on_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Down,
                crossterm::event::KeyModifiers::NONE,
            ),
        ));
        assert_eq!(app.tiles, vec![Some(second)]);
        app.on_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Up,
                crossterm::event::KeyModifiers::NONE,
            ),
        ));
        assert_eq!(app.tiles, vec![Some(first)]);
        // Wide enough for both, the full rail comes back, and the strip
        // goes: the agents are listed in one place per width.
        assert_eq!(app.layout_opts_at(170).rail, Rail::Full);
        assert!(!app.layout_opts_at(170).strip, "rail or strip, never both");
        assert!(
            app.layout_opts_at(120).strip,
            "no rail: the strip lists them"
        );
        let r = rows(&mut app, 200, 44);
        assert!(
            r.iter().take(4).any(|l| l.contains("╭ Agents"))
                && !r.iter().any(|l| l.contains("+ new")),
            "no strip beside the rail: {:?}",
            &r[..3]
        );
        // The focused agent's rail card carries the marker and its name.
        assert!(
            r.iter().any(|l| l.contains("▸ ● fix login")),
            "{:?}",
            &r[..4]
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_view_names_and_counts_its_own_agents_only() {
        let mut app = app_at(Opened::Harness, 140, 44);
        let folder = app
            .ctx
            .cwd
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        // Earlier sessions under the same HOME named after the folder, and
        // one another window still runs: none is this view's.
        for state in [
            TaskState::Finished {
                exit_code: Some(0),
                at: chrono::Utc::now(),
            },
            TaskState::Finished {
                exit_code: Some(0),
                at: chrono::Utc::now(),
            },
            TaskState::Running {
                since: Instant::now(),
            },
        ] {
            let mut t = ViewTask::from_audit(uuid::Uuid::new_v4(), PathBuf::from("/tmp/o.jsonl"));
            t.name = folder.clone();
            t.state = state;
            app.tasks.push(t);
        }
        let id = start(&mut app, Some(native(None, &[]))).unwrap().unwrap();
        let mine = app.tasks.iter().find(|t| t.id == id).unwrap();
        assert_eq!(mine.name, folder, "the same name as `--plain` gives");
        let order = app.order();
        let c = render::Counts::of(&app, &order);
        assert_eq!((c.running, c.done), (1, 0), "this view's agent alone");
        // A second agent of this view with the same default takes ` 2`.
        let second = app.launch(native(None, &[])).unwrap();
        let name = app
            .tasks
            .iter()
            .find(|t| t.id == second)
            .unwrap()
            .name
            .clone();
        assert_eq!(name, format!("{folder} 2"));
        app.stop_all();
    }

    #[test]
    fn the_header_is_the_same_after_govrun_and_govrun_launch() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for opened in [Opened::Harness, Opened::Launch] {
            let mut app = app_at(opened, 140, 40);
            lone_native(&mut app);
            let r = rows(&mut app, 140, 40);
            // One header in both modes: the name and the version, nothing
            // else (the model and mode are the rail's and the column's).
            assert_eq!(r[0].trim_end(), " ◆ GovRun Launcher 0.1.0", "no model yet");
            app.tasks[0].model = "claude-sonnet-5".into();
            let r = rows(&mut app, 140, 40);
            assert_eq!(r[0].trim_end(), " ◆ GovRun Launcher 0.1.0", "{}", r[0]);
            // Four footer hints, `n new` and `q quit` among them.
            app.typing = false;
            let (_, chips) = render::footer_parts(&app, 140);
            assert_eq!(chips.len(), 4, "{chips:?}");
            for k in ['n', 'q'] {
                assert!(chips.iter().any(|c| c.2 == hit::FooterKey::Key(k)));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_native_session_reads_its_mode_from_the_first_frame() {
        use crate::model::{enforcement_word, governance_text};
        for enforce in [true, false] {
            let want = if enforce { "enforced" } else { "observed" };
            // Adopted from the harness this launcher grew from, before
            // any event of its own.
            let mut app = app_at(Opened::Harness, 160, 50);
            app.ctx.enforce = enforce;
            let id = uuid::Uuid::new_v4();
            start_grown(&mut app, &Adopt { task: id }).unwrap();
            let t = app.tasks.iter().find(|t| t.id == id).unwrap();
            assert!(t.events.is_empty());
            assert_eq!(enforcement_word(t), want);
            assert!(
                governance_text(t).starts_with(if enforce {
                    "enforced"
                } else {
                    govrun_tui::mode_display(want)
                }),
                "{}",
                governance_text(t)
            );
            let (_, border) = render::pane_foot(
                t,
                std::path::Path::new("/w"),
                Some("main"),
                80,
                theme::Palette::new(theme::Depth::None),
            );
            let border: String = border.spans.iter().map(|s| s.content.to_string()).collect();
            assert!(border.contains(govrun_tui::mode_display(want)), "{border}");
            // Started by this launcher: the same from the first frame.
            let mut app = app_at(Opened::Launch, 160, 50);
            app.ctx.enforce = enforce;
            app.open_form();
            app.on_event(crossterm::event::Event::Key(
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                ),
            ));
            let t = app.tasks.last().unwrap();
            assert_eq!(t.engine, EngineId::Native);
            assert_eq!(enforcement_word(t), want);
            app.stop_all();
        }
        // The session's own record still decides once it lands.
        let mut t = ViewTask::from_audit(uuid::Uuid::new_v4(), PathBuf::from("/tmp/x.jsonl"));
        t.enforced = Some(true);
        t.enforced_preset = true;
        t.apply(govrun_core::Event {
            prev: None,
            id: uuid::Uuid::new_v4(),
            task_id: t.id,
            at: chrono::Utc::now(),
            kind: govrun_core::EventKind::TaskStarted {
                engine: EngineId::Native,
                model: "m".into(),
                cwd: "/w".into(),
                pid: None,
                enforced: Some(false),
                rules: None,
                name: None,
                session: None,
                continues: None,
            },
        });
        assert_eq!(crate::model::enforcement_word(&t), "observed");
    }

    #[cfg(unix)]
    #[test]
    fn an_idle_enforced_session_reads_enforced() {
        for enforce in [true, false] {
            let want = if enforce { "enforced" } else { "observed" };
            let other = if enforce { "observed" } else { "enforced" };
            let mut app = app_at(Opened::Harness, 160, 50);
            app.ctx.enforce = enforce;
            let id = uuid::Uuid::new_v4();
            let mut t = ViewTask::from_audit(id, app.ctx.audit.task_file(id));
            t.state = TaskState::Elsewhere;
            app.tasks.push(t);
            start_grown(&mut app, &Adopt { task: id }).unwrap();
            let screen = rows(&mut app, 160, 50).join("\n");
            assert!(screen.contains(govrun_tui::mode_display(want)), "{screen}");
            assert!(
                !screen.contains(govrun_tui::mode_display(other)),
                "{screen}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_grown_harness_session_is_tile_one_typed_into_and_never_recorded_here() {
        use govrun_engines::screens::{FIRST_SCREEN_ENV, GROW_TASK_ENV};
        // The harness the view grew from: its session already found as
        // running elsewhere, with its record so far.
        let mut app = app_at(Opened::Harness, 160, 50);
        let id = uuid::Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, app.ctx.audit.task_file(id));
        t.name = "fix login".into();
        t.model = "claude-sonnet-5".into();
        t.state = TaskState::Elsewhere;
        app.tasks.push(t);
        let adopt = Adopt { task: id };
        assert_eq!(start_grown(&mut app, &adopt).unwrap(), id);
        // Tile 1, the keyboard inside it, the same record (not a second).
        assert_eq!(app.tiles, vec![Some(id)]);
        assert_eq!(app.home_task, Some(id));
        assert!(app.typing);
        assert_eq!(app.tasks.len(), 1);
        let t = &app.tasks[0];
        assert!(t.adopted && t.owned.is_some());
        assert_eq!((t.name.as_str(), t.engine), ("fix login", EngineId::Native));
        // The tile is `govrun attach <session>`, marked as the first
        // screen (no secret: the harness decides which screen that is).
        let l = app.last_launch.as_ref().unwrap();
        assert_eq!(
            l.argv,
            ["/usr/bin/false", "attach", id.to_string().as_str()]
        );
        assert_eq!(env_of(&app, FIRST_SCREEN_ENV).as_deref(), Some("1"));
        assert_eq!(env_of(&app, GROW_TASK_ENV), None);
        // The view records nothing for it: the harness records its task.
        assert!(!app.ctx.audit.task_file(id).exists());
        // It ends (the stand-in exits at once): the view closes, and the
        // exit lines are the harness's to print, not the view's.
        let until = Instant::now() + Duration::from_secs(10);
        while app.tasks[0].is_live() && Instant::now() < until {
            app.refresh_owned();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(app.home_harness_ended());
        assert!(app.harness_exit_lines().is_empty());
        assert!(app.closing_lines().is_empty());
        assert!(!app.ctx.audit.task_file(id).exists());
        // The session comes from the one variable the harness set.
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        const TASK: &str = "0b9c5c38-6a51-4f0e-9d1c-2f7f2c3a1b4d";
        assert_eq!(
            Adopt::from_env(env(&[(GROW_TASK_ENV, TASK)])),
            Some(Adopt {
                task: uuid::Uuid::parse_str(TASK).unwrap(),
            })
        );
        assert_eq!(Adopt::from_env(env(&[(FIRST_SCREEN_ENV, "1")])), None);
        assert_eq!(Adopt::from_env(env(&[(GROW_TASK_ENV, "nope")])), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_view_closes_when_its_lone_harness_ends() {
        let wait_end = |app: &mut App| {
            let until = Instant::now() + Duration::from_secs(10);
            while app.tasks.iter().any(ViewTask::is_live) && Instant::now() < until {
                app.refresh_owned();
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                !app.tasks.iter().any(ViewTask::is_live),
                "the harness ended"
            );
        };
        // The stand-in harness (`false`) exits at once.
        let mut app = app_at(Opened::Harness, 140, 40);
        let id = start(&mut app, Some(native(None, &[]))).unwrap().unwrap();
        assert!(!app.home_harness_ended(), "still running");
        wait_end(&mut app);
        assert!(app.home_harness_ended());
        let lines = app.harness_exit_lines();
        let short = &id.to_string()[..8];
        assert_eq!(lines.len(), 2, "{lines:?}");
        // One format on every path: `agent <name> (<id>) · <status> ·
        // <counts> · <spend>`, then the indented audit path.
        let folder = app.ctx.cwd.file_name().unwrap().to_string_lossy();
        assert!(
            lines[0].starts_with(&format!("agent {folder} ({short}) · ")),
            "{lines:?}"
        );
        assert!(lines[0].ends_with(" · 0 recorded · $0.00"), "{lines:?}");
        assert_eq!(lines, app.closing_lines(), "the same two lines as q prints");
        assert!(lines[1].starts_with("  audit "), "{lines:?}");
        assert!(lines[1].ends_with(".jsonl"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("terminal restored")));
        // The harness's own code is the view's (0 after `/quit`; the
        // stand-in here exits 1).
        assert_eq!(exit_code_for(&app, Some(id)), app.exit_code_of(id).unwrap());

        // After `govrun launch`, or stopped from the view, it stays open.
        let mut app = app_at(Opened::Launch, 140, 40);
        start(&mut app, Some(native(None, &[]))).unwrap();
        wait_end(&mut app);
        assert!(!app.home_harness_ended());
        let mut app = app_at(Opened::Harness, 140, 40);
        start(&mut app, Some(native(None, &[]))).unwrap();
        app.tasks[0].stopped_by_user = true;
        wait_end(&mut app);
        assert!(!app.home_harness_ended());

        // Another agent in the window: it stays open too.
        let mut app = app_at(Opened::Harness, 160, 50);
        start(&mut app, Some(native(None, &[]))).unwrap();
        app.launch(native(Some("second"), &[])).unwrap();
        wait_end(&mut app);
        assert!(!app.home_harness_ended());
    }

    #[test]
    fn with_the_other_engines_off_the_form_offers_govrun_alone() {
        let mut ctx = test_support::context();
        ctx.other_engines = false;
        ctx.detected = vec![Detected {
            id: EngineId::Codex,
            path: PathBuf::from("/bin/codex"),
            version: None,
        }];
        let mut app = App::new(ctx, (40, 120));
        app.open_form();
        let labels: Vec<&str> = app
            .form
            .as_ref()
            .unwrap()
            .choices
            .iter()
            .map(app::Choice::label)
            .collect();
        assert_eq!(labels, ["govrun"]);
        app.ctx.other_engines = true;
        app.open_form();
        let n = app.form.as_ref().unwrap().choices.len();
        assert_eq!(n, 3, "govrun, codex, auto");
    }

    fn text(l: &ratatui::text::Line) -> String {
        l.spans.iter().map(|s| s.content.to_string()).collect()
    }

    fn task_of(kinds: Vec<govrun_core::EventKind>) -> ViewTask {
        let id = uuid::Uuid::new_v4();
        let mut t = ViewTask::from_audit(id, PathBuf::from("/tmp/x.jsonl"));
        for kind in kinds {
            t.apply(govrun_core::Event {
                prev: None,
                id: uuid::Uuid::new_v4(),
                task_id: id,
                at: chrono::Utc::now(),
                kind,
            });
        }
        t
    }

    #[test]
    fn an_observed_calls_recorded_verdict_reads_recorded_and_is_no_allow() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use govrun_core::{EventKind, VerdictKind};
        let t = task_of(vec![
            EventKind::TaskStarted {
                engine: EngineId::Native,
                model: "claude-sonnet-5".into(),
                cwd: "/w".into(),
                pid: None,
                enforced: Some(false),
                rules: None,
                name: None,
                session: None,
                continues: None,
            },
            EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "ls".into(),
                subject: String::new(),
            },
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Allow,
                rule: Some(govrun_core::RECORDED_RULE.into()),
                reason: None,
            },
            EventKind::ToolCall {
                tool: "bash".into(),
                command: Some("ls".into()),
                paths: vec![],
                exit_code: Some(0),
                bytes_returned: 3,
                error: None,
            },
        ]);
        assert_eq!(t.allow, 0, "the ✓ counts rule-decided calls only");
        assert_eq!(render::counter_phrase(&t), "1 recorded");
        assert_eq!(app::audit_counts(&t), "1 recorded");
        let p = theme::Palette::new(theme::Depth::None);
        for observed in [true, false] {
            let row: String = render::tool_call_row("bash", "recorded", "", observed, p)
                .iter()
                .map(|s| s.content.to_string())
                .collect();
            assert!(row.contains("recorded"), "{row}");
            assert!(!row.contains("would") && !row.contains("Allow"), "{row}");
        }
        let col: Vec<String> = render::column_lines(Some(&t), false, 32, p)
            .iter()
            .map(text)
            .collect();
        assert!(
            col.iter().any(|l| l == " 1 recorded · 0 waiting"),
            "{col:?}"
        );
        let row = col.iter().find(|l| l.contains("● bash")).expect("row");
        assert!(row.contains("recorded") && !row.contains("would"), "{row}");
        assert!(!col.iter().any(|l| l.contains('✓')), "{col:?}");

        // Enforced: `checked · blocked`.
        let t = task_of(vec![
            EventKind::TaskStarted {
                engine: EngineId::Native,
                model: "m".into(),
                cwd: "/w".into(),
                pid: None,
                enforced: Some(true),
                rules: None,
                name: None,
                session: None,
                continues: None,
            },
            EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "rm".into(),
                subject: String::new(),
            },
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Deny,
                rule: Some("no rm".into()),
                reason: None,
            },
        ]);
        assert_eq!(render::counter_phrase(&t), "1 checked · 1 blocked");
        assert_eq!(app::audit_counts(&t), "1 checked · 1 blocked");
    }

    #[test]
    fn no_wrapped_context_row_ends_or_starts_with_a_separator() {
        let t = task_of(vec![govrun_core::EventKind::ContextUsage {
            used: 400,
            window: 1_000_000,
            soft_cap_pct: 60,
            spills: 0,
            compactions: 0,
        }]);
        let p = theme::Palette::new(theme::Depth::None);
        for w in 16..90 {
            let rows: Vec<String> = render::context_lines(&t, w, p).iter().map(text).collect();
            for r in &rows {
                let r = r.trim();
                assert!(!r.ends_with('·') && !r.starts_with('·'), "{w}: {rows:?}");
                assert!(
                    unicode_width::UnicodeWidthStr::width(r) <= w,
                    "{w}: {rows:?}"
                );
            }
            let joined = rows
                .iter()
                .map(|r| r.trim())
                .collect::<Vec<_>>()
                .join(" · ");
            if w >= 36 {
                assert!(
                    joined.contains("400 tokens of 1M · compacts at 60%"),
                    "{joined}"
                );
            }
        }
        assert_eq!(
            render::wrap_parts("Context ##### 0% · 0k of 1M · compacts at 60%", " · ", 28),
            ["Context ##### 0% · 0k of 1M", "compacts at 60%"]
        );
    }

    #[test]
    fn ctrl_c_twice_exits_130_and_q_exits_0_on_every_path() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let ctrl_c = || Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        // On the rail: the first shows the hint in the footer.
        let mut app = app_at(Opened::Harness, 140, 44);
        let id = lone_native(&mut app);
        app.on_event(ctrl_c());
        let foot = text(&render::footer_line(&app, 140));
        assert!(foot.contains(app::CTRL_C_HINT), "{foot}");
        app.on_event(ctrl_c());
        assert!(app.quit && app.quit_by_ctrl_c);
        assert_eq!(exit_code_for(&app, Some(id)), CTRL_C_EXIT);
        assert_eq!(CTRL_C_EXIT, 130);
        // Typing into the harness: the first goes to it (the harness, or
        // its setup card, shows the hint itself, so the footer keeps its
        // own line), the second quits.
        let mut app = app_at(Opened::Harness, 140, 44);
        let id = lone_native(&mut app);
        app.tasks[0].screen = Some(std::sync::Arc::new(std::sync::Mutex::new(
            vt100::Parser::new(10, 40, 0),
        )));
        app.type_into_focused();
        assert!(app.typing);
        app.on_event(ctrl_c());
        assert!(!app.quit);
        assert!(app.tile_shows_ctrl_c_hint());
        let foot = text(&render::footer_line(&app, 140));
        assert!(!foot.contains(app::CTRL_C_HINT), "{foot}");
        assert!(foot.contains("typing into fix login"), "{foot}");
        app.on_event(ctrl_c());
        assert_eq!(exit_code_for(&app, Some(id)), CTRL_C_EXIT);
        // `q` with the agent running stops it and exits 0.
        let mut app = app_at(Opened::Harness, 140, 44);
        let id = lone_native(&mut app);
        app.tasks[0].owned = None;
        app.on_event(Event::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
        )));
        assert!(app.quit && !app.quit_by_ctrl_c);
        assert_eq!(exit_code_for(&app, Some(id)), 0);
        assert_eq!(exit_code_for(&app, None), 0);
    }

    /// Makes `app`'s harness a stand-in: `/bin/sh` reading `script` from
    /// the file `harness` in the agent's folder (the launch runs `<bin>
    /// harness …`), so no freshly written file is executed.
    #[cfg(unix)]
    fn stand_in_harness(app: &mut App, script: &str) {
        std::fs::write(app.ctx.cwd.join("harness"), script).unwrap();
        app.ctx.govrun_bin = PathBuf::from("/bin/sh");
    }

    /// Waits until task 0's screen shows `text`.
    #[cfg(unix)]
    fn wait_for_screen(app: &App, text: &str) {
        let until = Instant::now() + Duration::from_secs(20);
        let shows = |app: &App| {
            app.tasks[0]
                .screen
                .as_ref()
                .is_some_and(|s| s.lock().unwrap().screen().contents().contains(text))
        };
        while !shows(app) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(shows(app), "the stand-in harness printed {text}");
    }

    /// A stand-in harness that exits `code` on its first Ctrl-C, saying
    /// `ready` once it listens.
    #[cfg(unix)]
    fn ctrl_c_harness(code: i32) -> String {
        format!("trap 'exit {code}' INT\necho ready\nwhile :; do sleep 0.05; done\n")
    }

    #[cfg(unix)]
    #[test]
    fn a_harness_that_fails_at_start_says_why_on_the_exit_line() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut app = app_at(Opened::Harness, 140, 44);
        stand_in_harness(
            &mut app,
            "echo 'govrun harness: model: unknown model `qwen2.5-coder:7b`: add it to the catalog or set its context window in config\n  more detail' >&2\nexit 1\n",
        );
        let id = start(&mut app, Some(native(None, &[]))).unwrap().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !(app.all_finished() && !app.tasks.iter().any(ViewTask::is_live))
            && Instant::now() < until
        {
            app.refresh_owned();
            std::thread::sleep(Duration::from_millis(20));
        }
        // The reader may still be draining the last chunk.
        std::thread::sleep(Duration::from_millis(200));
        app.poll_audits();
        assert!(app.home_harness_ended());
        let lines = app.harness_exit_lines();
        let short = &id.to_string()[..8];
        let why = app::failure_text(&app.tasks[0]).expect("the error");
        assert!(
            why.starts_with("model: unknown model `qwen2.5-coder:7b`: add it to the catalog"),
            "{why}"
        );
        assert!(unicode_width::UnicodeWidthStr::width(why.as_str()) <= app::FAILURE_COLS);
        assert!(why.ends_with('…'), "cut at 80 columns: {why}");
        assert!(
            lines[0].contains(&format!("({short}) · failed · {why} · 0 recorded · $0.00")),
            "{lines:?}"
        );
        // The audit's `task_finished` carries the same line.
        let error = app
            .ctx
            .audit
            .read_task(id)
            .unwrap()
            .into_iter()
            .find_map(|e| match e.kind {
                govrun_core::EventKind::TaskFinished { error, .. } => Some(error),
                _ => None,
            })
            .expect("a finish row");
        assert_eq!(error.as_deref(), Some(why.as_str()));
        // One line, sanitised, secrets redacted.
        assert_eq!(app::failure_line("a\tb\n second"), "a b");
        assert!(
            !app::failure_line("key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789")
                .contains("abcdefghijklmnop")
        );
    }

    #[cfg(unix)]
    #[test]
    fn x_ends_an_idle_harness_completed_and_q_q_in_a_turn_exits_130() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let press = |app: &mut App, c: char| {
            app.on_event(Event::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )))
        };
        let finish = |app: &mut App| {
            let until = Instant::now() + Duration::from_secs(10);
            while !(app.all_finished() && !app.tasks.iter().any(ViewTask::is_live))
                && Instant::now() < until
            {
                app.refresh_owned();
                std::thread::sleep(Duration::from_millis(20));
            }
            app.poll_audits();
        };
        let finished = |app: &App, id: uuid::Uuid| {
            app.ctx
                .audit
                .read_task(id)
                .unwrap()
                .into_iter()
                .find_map(|e| match e.kind {
                    govrun_core::EventKind::TaskFinished {
                        exit_code, reason, ..
                    } => Some((exit_code, reason)),
                    _ => None,
                })
        };
        // `x` on an idle harness: it gets Ctrl-C twice and ends itself
        // `completed` with 0; the audit, the tile and the view agree.
        let mut app = app_at(Opened::Harness, 140, 44);
        stand_in_harness(&mut app, &ctrl_c_harness(0));
        let id = start(&mut app, Some(native(None, &[]))).unwrap().unwrap();
        wait_for_screen(&app, "ready");
        app.typing = false;
        press(&mut app, 'x');
        finish(&mut app);
        assert_eq!(
            finished(&app, id),
            Some((Some(0), Some(govrun_core::FinishReason::Completed)))
        );
        assert_eq!(app.tasks[0].recorded_exit, Some(0));
        assert!(!app.home_harness_ended(), "x keeps the view open");
        assert_eq!(exit_code_for(&app, Some(id)), 0);
        // `q q` during a turn: the harness cuts it (130), and so does the
        // view, as Ctrl-C twice would.
        let mut app = app_at(Opened::Harness, 140, 44);
        stand_in_harness(&mut app, &ctrl_c_harness(CTRL_C_EXIT));
        let id = start(&mut app, Some(native(None, &[]))).unwrap().unwrap();
        wait_for_screen(&app, "ready");
        app.typing = false;
        press(&mut app, 'q');
        press(&mut app, 'q');
        assert!(app.quit && !app.quit_by_ctrl_c);
        finish(&mut app);
        assert_eq!(
            finished(&app, id),
            Some((Some(130), Some(govrun_core::FinishReason::StoppedByYou)))
        );
        assert_eq!(exit_code_for(&app, Some(id)), CTRL_C_EXIT);
        // Stopped with signals (`x` escalated): never 129 from the view.
        app.tasks[0].stopped_by_user = true;
        assert_eq!(exit_code_for(&app, Some(id)), 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_setup_card_runs_nothing_records_nothing_and_says_so() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        // A setup launch: the harness's card in the tile, no model yet.
        let mut app = app_at(Opened::Harness, 140, 44);
        let mut spec = native(None, &[]);
        spec.setup = true;
        spec.model = String::new();
        let id = start(&mut app, Some(spec)).unwrap().unwrap();
        assert!(
            !owned::pending_ids().contains(&id),
            "no exit path writes a finish row for the card"
        );
        let t = app.tasks.iter().find(|t| t.id == id).unwrap();
        assert!(t.setup && t.model.is_empty());
        app.stop_all();
        app.tasks.clear();

        // The card still up (a live task with no model): the header
        // counts no agent, the title reads `<repo> · govrun · setup` (no
        // model), the column has no bare `-`, and leaving it prints one
        // line, no agent line and no audit path.
        let launch = govrun_engines::Launch {
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            visibility: govrun_core::Visibility::Process,
            notices: Vec::new(),
        };
        let folder = app
            .ctx
            .cwd
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut card = ViewTask::from_audit(uuid::Uuid::new_v4(), PathBuf::from("/tmp/c.jsonl"));
        let (pty, screen) = owned::OwnedPty::spawn(
            card.id,
            app.ctx.audit.clone(),
            &launch,
            &std::env::temp_dir(),
            10,
            40,
            app.dirty.clone(),
            |_| {},
        )
        .expect("spawn");
        owned::forget_pending(card.id);
        card.setup = true;
        card.name = folder.clone();
        card.engine = EngineId::Native;
        card.owned = Some(pty);
        card.screen = Some(screen);
        card.state = TaskState::Running {
            since: Instant::now(),
        };
        let cid = card.id;
        assert!(render::in_setup(&card));
        assert_eq!(render::tile_state_word(&card), "setup");
        let p = theme::Palette::new(theme::Depth::None);
        let title = text(&render::stage_tab(Some(&card), true, None, 80, p));
        assert!(title.contains(&format!("● {folder} · setup")), "{title}");
        assert!(!title.contains(" - "), "{title}");
        let col: Vec<String> = render::column_lines(Some(&card), false, 36, p)
            .iter()
            .map(text)
            .collect();
        assert!(!col.iter().any(|l| l.trim() == "-"), "{col:?}");
        app.tasks.push(card);
        app.tiles = vec![Some(cid)];
        app.selected = Some(cid);
        app.home_task = Some(cid);
        let order = app.order();
        let c = render::Counts::of(&app, &order);
        assert_eq!((c.running, c.done), (0, 0));
        let r = rows(&mut app, 140, 44);
        assert!(
            r[0].trim_end() == " ◆ GovRun Launcher 0.1.0",
            "no model yet: {}",
            r[0]
        );
        assert!(r[3].contains(" · setup"), "{}", r[3]);
        assert_eq!(
            app.harness_exit_lines(),
            vec![app::SETUP_NOTHING_STARTED.to_string()]
        );
        assert_eq!(app.closing_lines(), app.harness_exit_lines());
        assert_eq!(app::SETUP_NOTHING_STARTED, "setup · nothing started");
        app.stop_all();
    }

    #[test]
    fn ctrl_g_toggles_both_ways() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let ctrl_g = || Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        let mut app = app_at(Opened::Harness, 140, 44);
        lone_native(&mut app);
        app.tasks[0].screen = Some(std::sync::Arc::new(std::sync::Mutex::new(
            vt100::Parser::new(10, 40, 0),
        )));
        assert!(!app.typing);
        app.on_event(ctrl_g());
        assert!(app.typing, "from the rail, Ctrl-G goes into the harness");
        app.on_event(ctrl_g());
        assert!(!app.typing, "and back out");
        // The footer says where Ctrl-G goes; `? keys` is the footer's
        // alone, never repeated at the header's right.
        let r = rows(&mut app, 140, 44);
        assert!(!r[0].contains("? keys"), "{}", r[0]);
        assert!(r[43].contains("? keys"), "{}", r[43]);
        app.on_event(ctrl_g());
        let r = rows(&mut app, 140, 44);
        assert!(
            !r[0].contains("Ctrl-G"),
            "the header says no keys: {}",
            r[0]
        );
        assert!(
            r[43].contains("typing into fix login · Ctrl-G agents"),
            "{}",
            r[43]
        );
        assert!(!r[43].contains("back to GovRun"), "{}", r[43]);
        // The key reference lists the footer's keys, Ctrl-G and ↑/↓.
        let help: Vec<String> =
            render::help_lines(64, false, theme::Palette::new(theme::Depth::None))
                .iter()
                .map(text)
                .collect();
        let all = help.join("\n");
        for key in ["Ctrl-G", "n ", "q ", "s ", "x ", "g ", "↑/↓"] {
            assert!(all.contains(key), "{key}: {all}");
        }
        assert!(
            !all.contains("j k") && !all.contains("erminal mode"),
            "{all}"
        );
    }
}
