//! More screens on one harness. The harness listens on its session
//! socket ([`govrun_engines::screens`]); each client that attaches is a
//! screen: [`Multi`] draws every frame to the harness's own terminal and
//! to each screen at the smallest size among them, and [`Screens::drain`]
//! hands the harness the keys and clicks typed on any of them. One
//! harness, one process, one audit task, however many screens.
//!
//! [`attach`] is the other end: `govrun attach` in another terminal.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crossterm::event::Event as TermEvent;
use govrun_engines::screens::{self as wire, Hello, Incoming, LineSplitter, Listener};
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use uuid::Uuid;

/// Bytes bound for one screen, sent on flush. A screen whose queue is
/// full is not reading: it is marked dead and dropped.
pub struct ScreenOut {
    buf: Vec<u8>,
    tx: SyncSender<Vec<u8>>,
    dead: Arc<AtomicBool>,
}

impl Write for ScreenOut {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::take(&mut self.buf);
        if self.tx.try_send(chunk).is_err() {
            self.dead.store(true, Ordering::Release);
        }
        Ok(())
    }
}

/// One attached screen.
struct Client {
    size: (u16, u16),
    backend: CrosstermBackend<ScreenOut>,
    incoming: Receiver<Vec<u8>>,
    lines: LineSplitter,
    dead: Arc<AtomicBool>,
    /// The session's first screen (the launcher's tile after the harness
    /// grew into the launcher): its input has the harness's own terminal's
    /// full control, and Ctrl-C reaches the session instead of detaching.
    first: bool,
}

#[derive(Default)]
struct Inner {
    clients: Vec<Client>,
    /// A screen came or went, or changed size: the next frame is drawn
    /// whole, to every screen.
    changed: bool,
    /// The harness's own terminal size, as last drawn (for a query).
    local: Option<(u16, u16)>,
    /// Peers refused: another user's, a descendant's, past the per-process
    /// cap, or a thread that could not start.
    refused: u32,
    /// Waiting handshakes ended to make room for a newer peer.
    evicted: u32,
    /// Connections the accept loop took (refused ones included).
    accepted: u64,
    /// Refused plus evicted when the last note was taken, and when.
    noted: u64,
    last_note: Option<std::time::Instant>,
    /// The launcher this harness grew into, while its tile may still
    /// become the session's first screen (see [`Screens::expect_first`]).
    grow: Option<GrowArm>,
}

/// How long the launcher has to vouch, and then its tile to attach.
pub const FIRST_SCREEN_WAIT: Duration = Duration::from_secs(10);

/// The first screen the harness waits for after growing into the
/// launcher. Two walls: the launcher proves itself with the one-time token
/// the harness wrote to its standard input (and only the launcher's own
/// process may present it), and then only a screen the launcher itself
/// started is admitted. Each step has [`FIRST_SCREEN_WAIT`]; a wrong token
/// spends it.
struct GrowArm {
    /// `None` once presented, right or wrong.
    token: Option<String>,
    launcher: u32,
    vouched: bool,
    until: std::time::Instant,
}

/// The attached screens of one harness, and its listening socket.
pub struct Screens {
    inner: Arc<Mutex<Inner>>,
    /// The socket for the session's current id, and the flag that retires
    /// its accept loop when `/clear` moves the session to a new id.
    listener: Mutex<Bound>,
    stop: Arc<AtomicBool>,
    /// Who counts as this harness's descendant, and how a parent is found
    /// (kept for the accept loop of a rebound socket).
    descendant: Option<fn(u32) -> bool>,
    parent: fn(u32) -> Option<u32>,
}

/// One bound socket and its accept loop's retire flag.
struct Bound {
    listener: Arc<Listener>,
    retired: Arc<AtomicBool>,
    id: Uuid,
}

impl std::fmt::Debug for Screens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screens")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

fn guard(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Screens {
    /// Listens for session `id` in the socket folder. Refused: another
    /// user's peers, any process the harness started (the agent's
    /// tools), and as a screen any process working in or run from
    /// `workspace`.
    pub fn start(id: Uuid, workspace: &Path) -> io::Result<Screens> {
        let dir = wire::socket_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no data folder"))?;
        let guard = wire::Guard::here(Some(workspace.to_path_buf()));
        Self::serve(Listener::bind(&dir, id)?.with_guard(guard), id)
    }

    /// [`Screens::start`] in `dir`.
    pub fn start_in(dir: &Path, id: Uuid) -> io::Result<Screens> {
        Self::serve(Listener::bind(dir, id)?, id)
    }

    /// Serves an already bound listener.
    pub fn serve(listener: Listener, id: Uuid) -> io::Result<Screens> {
        Self::serve_as(listener, id, None, wire::parent_pid)
    }

    /// [`Screens::serve`], with who counts as this harness's descendant
    /// (`None`: the listener's guard) and how a parent is found, so tests
    /// can play the launcher and its tile from one process.
    fn serve_as(
        listener: Listener,
        id: Uuid,
        descendant: Option<fn(u32) -> bool>,
        parent: fn(u32) -> Option<u32>,
    ) -> io::Result<Screens> {
        let listener = Arc::new(listener);
        let inner = Arc::new(Mutex::new(Inner::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let retired = Arc::new(AtomicBool::new(false));
        accept_loop(
            listener.clone(),
            inner.clone(),
            stop.clone(),
            retired.clone(),
            descendant,
            parent,
        )?;
        Ok(Screens {
            inner,
            listener: Mutex::new(Bound {
                listener,
                retired,
                id,
            }),
            stop,
            descendant,
            parent,
        })
    }

    fn bound(&self) -> MutexGuard<'_, Bound> {
        self.listener.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn id(&self) -> Uuid {
        self.bound().id
    }

    /// `/clear`: the session goes on under `id`. A socket is bound for
    /// `id` with the same rules (this user alone, the same guard) and its
    /// accept loop started; only then is the old id's loop retired and
    /// its socket removed. Screens already attached stay attached. On
    /// Windows the pipe is renamed the same way (the old name closes once
    /// its loop ends). An error changes nothing: the session still
    /// listens under the old id.
    pub fn rebind(&self, id: Uuid) -> io::Result<()> {
        self.rebind_with(id, None)
    }

    /// `/cd`: [`Screens::rebind`], the new socket guarding the new
    /// workspace (a process working there is refused as a screen, as one
    /// working in the old folder was).
    pub fn rebind_in(&self, id: Uuid, workspace: &Path) -> io::Result<()> {
        self.rebind_with(id, Some(workspace))
    }

    fn rebind_with(&self, id: Uuid, workspace: Option<&Path>) -> io::Result<()> {
        let mut b = self.bound();
        if b.id == id {
            return Ok(());
        }
        let next = b.listener.successor(id)?;
        let next = Arc::new(match workspace {
            Some(ws) => next.with_guard(wire::Guard::here(Some(ws.to_path_buf()))),
            None => next,
        });
        let retired = Arc::new(AtomicBool::new(false));
        accept_loop(
            next.clone(),
            self.inner.clone(),
            self.stop.clone(),
            retired.clone(),
            self.descendant,
            self.parent,
        )?;
        #[cfg(test)]
        rebind_pause();
        // The old loop: told to stop, then woken while its path still
        // exists, so it is not left blocked in accept; then its path goes.
        b.retired.store(true, Ordering::Release);
        b.listener.wake();
        b.listener.unlink();
        *b = Bound {
            listener: next,
            retired,
            id,
        };
        Ok(())
    }

    /// The socket (or pipe) this harness listens on.
    pub fn path(&self) -> PathBuf {
        self.bound().listener.path().to_path_buf()
    }

    /// The session's short id, as `govrun attach` takes it.
    pub fn short_id(&self) -> String {
        self.id().to_string().chars().take(8).collect()
    }

    /// Attached screens (the harness's own terminal not counted).
    pub fn count(&self) -> usize {
        guard(&self.inner).clients.len()
    }

    /// The attached screens' sizes, in the order they came.
    pub fn sizes(&self) -> Vec<(u16, u16)> {
        guard(&self.inner).clients.iter().map(|c| c.size).collect()
    }

    /// Peers refused so far (another user's, a descendant's, one past
    /// its process's cap).
    pub fn refused(&self) -> u32 {
        guard(&self.inner).refused
    }

    /// Waiting handshakes evicted so far to make room for newer peers.
    pub fn evicted(&self) -> u32 {
        guard(&self.inner).evicted
    }

    /// Connections the accept loop took so far.
    pub fn accepted(&self) -> u64 {
        guard(&self.inner).accepted
    }

    /// The audit note for peers refused or evicted since the last one, at
    /// most one per [`REFUSED_NOTE_EVERY`]; never one per connection.
    pub fn take_note(&self, now: std::time::Instant) -> Option<String> {
        let mut g = guard(&self.inner);
        let total = u64::from(g.refused) + u64::from(g.evicted);
        if total <= g.noted
            || g.last_note
                .is_some_and(|t| now.saturating_duration_since(t) < REFUSED_NOTE_EVERY)
        {
            return None;
        }
        let new = total - g.noted;
        g.noted = total;
        g.last_note = Some(now);
        Some(format!(
            "{new} peer(s) refused or evicted on the session socket since the last note"
        ))
    }

    /// The harness grew into the launcher `launcher` (its process id) and
    /// wrote it `token`: that process may vouch with the token once, and
    /// then the next screen it started itself is this session's first
    /// screen, with full control, though a process this harness started.
    /// Each step within [`FIRST_SCREEN_WAIT`].
    pub fn expect_first(&self, token: String, launcher: u32) {
        guard(&self.inner).grow = Some(GrowArm {
            token: Some(token),
            launcher,
            vouched: false,
            until: std::time::Instant::now() + FIRST_SCREEN_WAIT,
        });
    }

    /// [`Screens::expect_first`] with its own deadline (tests).
    #[cfg(test)]
    #[cfg_attr(windows, allow(dead_code))]
    fn expect_first_until(&self, token: String, launcher: u32, until: std::time::Instant) {
        guard(&self.inner).grow = Some(GrowArm {
            token: Some(token),
            launcher,
            vouched: false,
            until,
        });
    }

    /// Forgets the launcher's claim (it ended, or never started).
    pub fn forget_first(&self) {
        guard(&self.inner).grow = None;
    }

    /// True while the first screen is attached.
    pub fn first_attached(&self) -> bool {
        guard(&self.inner).clients.iter().any(|c| c.first)
    }

    /// True once since a screen came, went or changed size.
    pub fn take_changed(&self) -> bool {
        std::mem::take(&mut guard(&self.inner).changed)
    }

    /// The input typed on every screen since the last call, in order per
    /// screen. Screens that closed are dropped; a detach key never
    /// reaches the harness.
    pub fn drain(&self) -> Vec<TermEvent> {
        self.drain_tagged().into_iter().map(|(_, e)| e).collect()
    }

    /// [`Screens::drain`], each event with whether the first screen typed
    /// it. The first screen's Ctrl-C and Ctrl-\ are the session's keys.
    pub fn drain_tagged(&self) -> Vec<(bool, TermEvent)> {
        let mut g = guard(&self.inner);
        let mut out = Vec::new();
        let mut changed = false;
        for c in &mut g.clients {
            loop {
                match c.incoming.try_recv() {
                    Ok(chunk) => {
                        for line in c.lines.push(&chunk) {
                            match wire::decode_line(&line) {
                                Some(Incoming::Size(cols, rows)) => {
                                    if c.size != (cols, rows) {
                                        c.size = (cols, rows);
                                        changed = true;
                                    }
                                }
                                // Ctrl-\ or Ctrl-C on an attached screen:
                                // that screen leaves, the turn runs on.
                                Some(Incoming::Event(TermEvent::Key(k)))
                                    if !c.first && (wire::is_detach(&k) || is_ctrl_c(&k)) =>
                                {
                                    c.dead.store(true, Ordering::Release);
                                }
                                Some(Incoming::Event(ev)) => out.push((c.first, ev)),
                                None => {}
                            }
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        c.dead.store(true, Ordering::Release);
                        break;
                    }
                }
            }
        }
        let before = g.clients.len();
        g.clients.retain(|c| !c.dead.load(Ordering::Acquire));
        g.changed |= changed || g.clients.len() != before;
        out
    }

    fn each(&self, mut f: impl FnMut(&mut CrosstermBackend<ScreenOut>)) {
        for c in &mut guard(&self.inner).clients {
            f(&mut c.backend);
        }
    }

    fn set_local(&self, size: Option<(u16, u16)>) {
        guard(&self.inner).local = size;
    }
}

#[cfg(test)]
thread_local! {
    // Run by `Screens::rebind` on this thread between "the new socket
    // serves" and "the old one is retired" (tests park it there).
    static REBIND_PAUSE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn rebind_pause() {
    if let Some(f) = REBIND_PAUSE.with(|p| p.borrow_mut().take()) {
        f();
    }
}

/// The most peers whose first line is awaited at once (each holds a
/// socket and a thread for up to the hello wait). A newer peer evicts the
/// oldest waiting one, so a process that holds many silent connections
/// cannot keep the owner out.
const MAX_PENDING_HELLOS: usize = 16;
/// The most handshakes one peer process may have waiting; more from it
/// are closed at once.
const MAX_PENDING_PER_PID: usize = 2;
/// Refusals in a row after which the accept loop sleeps a millisecond, so
/// a flood of refused connections cannot burn a core.
const REFUSALS_BEFORE_PAUSE: u32 = 64;
/// The least time between two audit notes about refused peers.
pub const REFUSED_NOTE_EVERY: Duration = Duration::from_secs(60);

/// The handshakes waiting for a first line, oldest first.
#[derive(Default)]
struct Waiting {
    next: u64,
    slots: std::collections::VecDeque<(u64, u32, Arc<wire::Evict>)>,
}

/// Frees a waiting handshake's slot when its thread ends (or never ran).
struct Slot(Arc<Mutex<Waiting>>, u64);

impl Drop for Slot {
    fn drop(&mut self) {
        let mut w = self.0.lock().unwrap_or_else(|e| e.into_inner());
        w.slots.retain(|(id, _, _)| *id != self.1);
    }
}

/// Takes a waiting slot for a peer of `pid`: `None` when that process
/// already has [`MAX_PENDING_PER_PID`] waiting. When all
/// [`MAX_PENDING_HELLOS`] are taken the oldest is evicted (the flag says
/// so).
fn take_slot(
    waiting: &Arc<Mutex<Waiting>>,
    pid: u32,
    evict: Arc<wire::Evict>,
) -> Option<(Slot, bool)> {
    let mut w = waiting.lock().unwrap_or_else(|e| e.into_inner());
    if w.slots.iter().filter(|(_, p, _)| *p == pid).count() >= MAX_PENDING_PER_PID {
        return None;
    }
    let mut evicted = false;
    if w.slots.len() >= MAX_PENDING_HELLOS
        && let Some((_, _, old)) = w.slots.pop_front()
    {
        old.evict();
        evicted = true;
    }
    w.next += 1;
    let id = w.next;
    w.slots.push_back((id, pid, evict));
    Some((Slot(waiting.clone(), id), evicted))
}

/// A descendant of this harness (a tool's child) may only connect as the
/// launcher it grew into, vouching, or that launcher's tile: anything else
/// is refused here, in the accept loop, before a thread or a read.
fn descendant_may_handshake(
    inner: &Mutex<Inner>,
    pid: u32,
    parent: fn(u32) -> Option<u32>,
) -> bool {
    let g = guard(inner);
    g.grow
        .as_ref()
        .is_some_and(|a| pid == a.launcher || (a.vouched && parent(pid) == Some(a.launcher)))
}

/// Accepts on `listener` until the harness ends (`stop`) or `/clear`
/// moves the session to a new socket (`retired`). Another user's peers
/// and descendants that may not be a screen are closed here at once,
/// before a slot or a thread. A process has at most
/// [`MAX_PENDING_PER_PID`] handshakes waiting, at most
/// [`MAX_PENDING_HELLOS`] wait in all (a newer peer evicts the oldest),
/// a thread that cannot start closes its peer, and a run of refusals
/// pauses the loop: silent peers can neither use up the harness's file
/// descriptors or threads nor keep the owner out.
fn accept_loop(
    listener: Arc<Listener>,
    inner: Arc<Mutex<Inner>>,
    stop: Arc<AtomicBool>,
    retired: Arc<AtomicBool>,
    descendant: Option<fn(u32) -> bool>,
    parent: fn(u32) -> Option<u32>,
) -> io::Result<()> {
    let done = {
        let stop = stop.clone();
        move || stop.load(Ordering::Acquire) || retired.load(Ordering::Acquire)
    };
    let waiting = Arc::new(Mutex::new(Waiting::default()));
    std::thread::Builder::new()
        .name("govrun-screens".into())
        .spawn(move || {
            let mut refusals = 0u32;
            let refuse = |inner: &Mutex<Inner>, refusals: &mut u32| {
                guard(inner).refused += 1;
                *refusals += 1;
                if *refusals % REFUSALS_BEFORE_PAUSE == 0 {
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            while !done() {
                let got = listener.accept_peer_marked();
                guard(&inner).accepted += 1;
                match got {
                    // Woken on the way out, or a peer racing a rebind:
                    // served by nobody.
                    Ok(_) if done() => break,
                    Ok((s, pid, marked)) => {
                        let descendant = descendant.map_or(marked, |f| f(pid));
                        if descendant && !descendant_may_handshake(&inner, pid, parent) {
                            drop(s);
                            refuse(&inner, &mut refusals);
                            continue;
                        }
                        let evict = Arc::new(wire::Evict::of(&s));
                        let Some((slot, evicted)) = take_slot(&waiting, pid, evict.clone()) else {
                            drop(s);
                            refuse(&inner, &mut refusals);
                            continue;
                        };
                        if evicted {
                            guard(&inner).evicted += 1;
                        }
                        let hello_inner = inner.clone();
                        let stop = stop.clone();
                        let refuse_guard = listener.guard_of().clone();
                        // Each first line is read on its own thread, so a
                        // silent peer holds up nobody. A thread that cannot
                        // start drops the closure: the peer closes and its
                        // slot is freed.
                        let started = std::thread::Builder::new()
                            .name("govrun-screen-hello".into())
                            .spawn(move || {
                                let _slot = slot;
                                if !stop.load(Ordering::Acquire) {
                                    handshake(
                                        s,
                                        &evict,
                                        &hello_inner,
                                        Peer {
                                            pid,
                                            descendant,
                                            parent,
                                        },
                                        |kind| {
                                            kind == Kind::Screen
                                                && refuse_guard.refuse_screen(pid).is_some()
                                        },
                                    );
                                }
                            });
                        if started.is_err() {
                            refuse(&inner, &mut refusals);
                        } else {
                            refusals = 0;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        refuse(&inner, &mut refusals)
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        })?;
    Ok(())
}

impl Screens {
    /// Stops listening at once: the socket goes and attached screens are
    /// let go (a `/cd` whose socket could not move to the new folder).
    pub fn close(&self) {
        self.stop.store(true, Ordering::Release);
        let listener = self.bound().listener.clone();
        listener.wake();
        #[cfg(unix)]
        let _ = std::fs::remove_file(listener.path());
        guard(&self.inner).clients.clear();
    }

    /// Whether [`Screens::close`] ran.
    pub fn closed(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

impl Drop for Screens {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let listener = self.bound().listener.clone();
        listener.wake();
        // The socket goes with the harness, not with the accept thread.
        #[cfg(unix)]
        let _ = std::fs::remove_file(listener.path());
        guard(&self.inner).clients.clear();
    }
}

/// What a peer asked to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Query,
    Screen,
}

/// Who connected: its process id, whether this harness started it, and
/// how its parent is found.
pub struct Peer {
    pub pid: u32,
    pub descendant: bool,
    pub parent: fn(u32) -> Option<u32>,
}

/// Reads a peer's first line: a vouch is answered and closed, a query is
/// answered and closed, a screen is added and the next frame is drawn
/// whole. A process this harness started is refused, but for the
/// launcher it grew into and that launcher's tile (see
/// [`Screens::expect_first`]). `refuse` closes a peer without a reply.
fn handshake(
    mut s: wire::Stream,
    evict: &wire::Evict,
    inner: &Mutex<Inner>,
    peer: Peer,
    refuse: impl Fn(Kind) -> bool,
) {
    let Ok(line) = wire::read_hello_with(&mut s, evict) else {
        return;
    };
    if let Some(token) = wire::hello_vouch(&line) {
        let ok = take_vouch(inner, &token, peer.pid);
        let _ = s.write_all(if ok { b"ok\n" } else { b"no\n" });
        if !ok {
            guard(inner).refused += 1;
        }
        return;
    }
    let hello = wire::parse_hello(&line);
    let kind = match hello {
        Ok(Hello::Query) => Kind::Query,
        _ => Kind::Screen,
    };
    let first = matches!(hello, Ok(Hello::Screen { .. }))
        && peer.descendant
        && take_first(inner, (peer.parent)(peer.pid));
    if !first && (peer.descendant || refuse(kind)) {
        guard(inner).refused += 1;
        return;
    }
    match hello {
        Ok(Hello::Query) => {
            let sizes = {
                let g = guard(inner);
                g.local
                    .into_iter()
                    .chain(g.clients.iter().map(|c| c.size))
                    .collect::<Vec<_>>()
            };
            let _ = s.write_all(wire::screens_reply(&sizes).as_bytes());
        }
        Ok(Hello::Screen { cols, rows }) => {
            let Ok(link) = wire::link(s) else {
                return;
            };
            let dead = Arc::new(AtomicBool::new(false));
            let out = ScreenOut {
                buf: Vec::new(),
                tx: link.outgoing,
                dead: dead.clone(),
            };
            let mut g = guard(inner);
            g.clients.push(Client {
                size: (cols, rows),
                backend: CrosstermBackend::new(out),
                incoming: link.incoming,
                lines: LineSplitter::default(),
                dead,
                first,
            });
            g.changed = true;
        }
        Err(_) => {}
    }
}

/// The launcher presents its token: true when it is the launcher's own
/// process with the right token in time. The token is spent either way.
fn take_vouch(inner: &Mutex<Inner>, token: &str, pid: u32) -> bool {
    let mut g = guard(inner);
    let Some(arm) = g.grow.as_mut() else {
        return false;
    };
    let Some(want) = arm.token.take() else {
        return false;
    };
    let now = std::time::Instant::now();
    if now > arm.until || pid != arm.launcher || !wire::same_token(&want, token) {
        g.grow = None;
        return false;
    }
    arm.vouched = true;
    arm.until = now + FIRST_SCREEN_WAIT;
    true
}

/// A screen whose parent is `parent` asks to be the first: true, and the
/// claim gone, when the launcher vouched and started it, in time.
fn take_first(inner: &Mutex<Inner>, parent: Option<u32>) -> bool {
    let mut g = guard(inner);
    let ok = g.grow.as_ref().is_some_and(|a| {
        a.vouched && parent == Some(a.launcher) && std::time::Instant::now() <= a.until
    });
    if ok {
        g.grow = None;
    }
    ok
}

/// What an attached screen is told when it tries to answer an ask.
pub const ASK_ELSEWHERE: &str = "answer on the first screen or in the launcher";

/// The commands only the first screen runs: they change how the session
/// is governed or run, or end it.
pub const FIRST_SCREEN_ONLY: &[&str] = &[
    "/mode",
    "/effort",
    "/provider",
    "/model",
    "/auto",
    "/manual",
    "/mouse",
    "/voice",
    "/gc",
    "/permissions",
    "/remote",
    "/undo",
    "/rewind",
    "/add-dir",
    "/clear",
    "/reset",
    "/launcher",
    "/quit",
    "/exit",
];

/// The command in `input` an attached screen may not run (`/learn
/// apply` and `/memory forget` among them); `None` when it may.
pub fn refused_slash(input: &str) -> Option<String> {
    let words: Vec<&str> = input.split_whitespace().collect();
    let first = words.first()?.to_ascii_lowercase();
    if FIRST_SCREEN_ONLY.contains(&first.as_str()) {
        return Some(first);
    }
    let second = words.get(1).map(|w| w.to_ascii_lowercase());
    match (first.as_str(), second.as_deref()) {
        ("/learn", Some("apply")) => Some("/learn apply".to_string()),
        ("/memory", Some("forget")) => Some("/memory forget".to_string()),
        ("/roots", Some("forget")) => Some("/roots forget".to_string()),
        // Showing where the session is is fine anywhere; moving it is not.
        ("/cd", Some(_)) => Some("/cd".to_string()),
        // Reading the jobs is fine anywhere; stopping one is not.
        ("/jobs", Some("stop")) => Some("/jobs stop".to_string()),
        // Listing the MCP servers is fine anywhere; adding, removing,
        // turning on or off and testing (it starts one) are not.
        ("/mcp", Some(w @ ("add" | "remove" | "enable" | "disable" | "test"))) => {
            Some(format!("/mcp {w}"))
        }
        // Showing the lists is fine anywhere; confirming is not.
        ("/egress", Some(_)) => Some("/egress confirm".to_string()),
        // Showing the budget is fine anywhere; changing it is not.
        ("/budget", Some(_)) => Some("/budget".to_string()),
        // Showing the limit is fine anywhere; setting it is not.
        ("/limit", Some(_)) => Some("/limit".to_string()),
        // Listing the queue is fine anywhere; changing or running it is not.
        ("/queue", Some(_)) => Some("/queue".to_string()),
        // Listing the schedules is fine anywhere; setting, stopping or
        // resuming one is not.
        ("/schedule-task", Some(w)) if w != "list" => Some("/schedule-task".to_string()),
        // Asking a question is fine anywhere; changing the decision slot
        // (pick, off, delegation, confirmation) is not.
        ("/decide", Some(w @ ("model" | "off" | "delegate" | "confirm")))
            if !input.contains('|') =>
        {
            Some(format!("/decide {w}"))
        }
        _ => None,
    }
}

/// Ctrl-C: on an attached screen it detaches that screen.
pub fn is_ctrl_c(k: &crossterm::event::KeyEvent) -> bool {
    k.modifiers
        .contains(crossterm::event::KeyModifiers::CONTROL)
        && matches!(k.code, crossterm::event::KeyCode::Char('c'))
}

/// The lines `/screens` shows.
pub fn screens_lines(
    local: Option<(u16, u16)>,
    attached: &[(u16, u16)],
    short: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let n = usize::from(local.is_some()) + attached.len();
    let head = if n == 1 {
        "1 screen".to_string()
    } else {
        format!("{n} screens")
    };
    out.push(head);
    if let Some((c, r)) = local {
        out.push(format!("· this terminal {c}x{r}"));
    }
    for (i, (c, r)) in attached.iter().enumerate() {
        out.push(format!("· attached {} {c}x{r}", i + 1));
    }
    match short {
        Some(id) => out.push(format!(
            "attach another terminal: govrun attach {id} · Ctrl-\\ there detaches"
        )),
        None => out.push("no session socket: this session cannot take another screen".to_string()),
    }
    out
}

/// The harness's own terminal plus every attached screen, drawn at the
/// smallest size among them.
pub struct Multi<B: Backend> {
    local: Option<B>,
    screens: Option<Arc<Screens>>,
}

impl<B: Backend> Multi<B> {
    pub fn new(local: B, screens: Option<Arc<Screens>>) -> Multi<B> {
        Multi {
            local: Some(local),
            screens,
        }
    }

    /// The harness's own terminal is gone (its window closed while other
    /// screens stay): frames go to the screens alone.
    pub fn lose_local(&mut self) {
        self.local = None;
        if let Some(s) = &self.screens {
            s.set_local(None);
        }
    }

    /// The harness's own terminal is back (the launcher it grew into
    /// closed while the session runs on): frames go to it again.
    pub fn regain_local(&mut self, local: B) {
        self.local = Some(local);
    }

    /// True once the harness's own terminal is gone.
    pub fn local_lost(&self) -> bool {
        self.local.is_none()
    }

    /// Attached screens.
    pub fn attached(&self) -> usize {
        self.screens.as_ref().map_or(0, |s| s.count())
    }

    /// A failure writing to the harness's own terminal: with another
    /// screen attached the terminal is let go, else the error stands.
    fn local_failed(&mut self, e: io::Error) -> io::Result<()> {
        if self.attached() > 0 {
            self.lose_local();
            Ok(())
        } else {
            Err(e)
        }
    }

    fn fan(
        &mut self,
        mut local: impl FnMut(&mut B) -> io::Result<()>,
        mut screen: impl FnMut(&mut CrosstermBackend<ScreenOut>) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(l) = &mut self.local
            && let Err(e) = local(l)
        {
            self.local_failed(e)?;
        }
        if let Some(s) = &self.screens {
            s.each(|c| {
                let _ = screen(c);
            });
        }
        Ok(())
    }
}

impl<B: Backend> Backend for Multi<B> {
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let cells: Vec<(u16, u16, &'a Cell)> = content.collect();
        self.fan(
            |l| l.draw(cells.iter().copied()),
            |c| c.draw(cells.iter().copied()),
        )
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.fan(|l| l.append_lines(n), |c| c.append_lines(n))
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.fan(|l| l.hide_cursor(), |c| c.hide_cursor())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.fan(|l| l.show_cursor(), |c| c.show_cursor())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        match &mut self.local {
            Some(l) => l.get_cursor_position(),
            None => Ok(Position::ORIGIN),
        }
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let p: Position = position.into();
        self.fan(|l| l.set_cursor_position(p), |c| c.set_cursor_position(p))
    }

    fn clear(&mut self) -> io::Result<()> {
        self.fan(|l| l.clear(), |c| c.clear())
    }

    fn clear_region(&mut self, t: ClearType) -> io::Result<()> {
        self.fan(|l| l.clear_region(t), |c| c.clear_region(t))
    }

    fn size(&self) -> io::Result<Size> {
        // A local terminal that cannot say its size (its window going)
        // leaves the screens' sizes.
        let local = self.local.as_ref().and_then(|l| l.size().ok());
        if let Some(s) = &self.screens {
            s.set_local(local.map(|z| (z.width, z.height)));
        }
        let sizes = local
            .map(|z| (z.width, z.height))
            .into_iter()
            .chain(self.screens.as_ref().map(|s| s.sizes()).unwrap_or_default());
        Ok(smallest(sizes).map_or(Size::new(80, 24), |(w, h)| Size::new(w, h)))
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize {
            columns_rows: self.size()?,
            pixels: Size::default(),
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.fan(|l| l.flush(), Write::flush)
    }
}

/// The smallest width and the smallest height among `sizes` (each side on
/// its own, so every screen shows the whole frame).
pub fn smallest(sizes: impl Iterator<Item = (u16, u16)>) -> Option<(u16, u16)> {
    sizes.fold(None, |acc, (w, h)| match acc {
        None => Some((w, h)),
        Some((aw, ah)) => Some((aw.min(w), ah.min(h))),
    })
}

/// SIGHUP: the harness's own window closed. With other screens attached
/// the harness keeps running on them; alone, the session ends cleanly
/// (see [`crate::lifecycle`]).
#[cfg(unix)]
#[derive(Default)]
pub struct Hangup {
    flag: Arc<AtomicBool>,
    armed: bool,
}

#[cfg(unix)]
impl Hangup {
    /// Catches SIGHUP from now on.
    pub fn arm(&mut self) {
        if !self.armed {
            self.armed =
                signal_hook::flag::register(signal_hook::consts::SIGHUP, self.flag.clone()).is_ok();
        }
    }

    /// True once per SIGHUP caught.
    pub fn fired(&self) -> bool {
        self.flag.swap(false, Ordering::AcqRel)
    }
}

/// SIGTERM, caught so the session ends cleanly (see [`crate::lifecycle`]).
#[cfg(unix)]
pub struct Terminated(Arc<AtomicBool>);

#[cfg(unix)]
impl Terminated {
    /// Catches SIGTERM from now on.
    pub fn arm() -> Terminated {
        let flag = Arc::new(AtomicBool::new(false));
        let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, flag.clone());
        Terminated(flag)
    }

    /// True once per SIGTERM caught.
    pub fn fired(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

// ---- the attaching side -------------------------------------------------------

/// How an attached screen ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachEnd {
    /// Ctrl-\ (the harness keeps running).
    Detached,
    /// The harness ended, or closed the connection.
    Ended,
}

/// Runs this terminal as a screen of the harness on `stream` until Ctrl-\
/// or the harness ends.
pub fn attach(stream: wire::Stream) -> io::Result<AttachEnd> {
    attach_as(stream, false)
}

/// [`attach`], as the session's first screen when `first` (the tile of
/// the launcher the harness grew into, which the harness admits as such):
/// Ctrl-C and Ctrl-\ go to the session (the launcher quits it as it quits
/// any harness), and the screen ends with it.
pub fn attach_as(stream: wire::Stream, first: bool) -> io::Result<AttachEnd> {
    use crossterm::event;
    use crossterm::terminal;

    let mut stream = stream;
    let (cols, rows) = terminal::size()?;
    stream.write_all(wire::hello_line(cols.max(1), rows.max(1)).as_bytes())?;
    let link = wire::link(stream)?;

    terminal::enable_raw_mode()?;
    let caps = govrun_tui::term_caps();
    let plan = crate::term::ScreenPlan {
        alternate: caps.alternate_screen(),
        mouse: caps.mouse(),
    };
    let mut out = io::stdout();
    if let Err(e) = crate::term::enter_screen(&mut out, plan) {
        let _ = terminal::disable_raw_mode();
        return Err(e);
    }
    crate::term::install_panic_hook();
    crate::term::set_active(true);
    // SIGTERM or SIGHUP: leave as a detach, with the terminal restored.
    #[cfg(unix)]
    let ended = {
        let flag = Arc::new(AtomicBool::new(false));
        for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP] {
            let _ = signal_hook::flag::register(sig, flag.clone());
        }
        flag
    };
    let result = (|| -> io::Result<AttachEnd> {
        loop {
            #[cfg(unix)]
            if ended.load(Ordering::Acquire) {
                return Ok(AttachEnd::Detached);
            }
            // Waits a tick for the harness's bytes: a closed link ends the
            // loop instead of being polled again.
            if !pump(&link.incoming, &mut out, ATTACH_TICK)? {
                return Ok(AttachEnd::Ended);
            }
            if !event::poll(Duration::ZERO)? {
                continue;
            }
            let line = match event::read()? {
                // Ctrl-C here detaches too: it never stops the turn.
                TermEvent::Key(k) if !first && (wire::is_detach(&k) || is_ctrl_c(&k)) => {
                    return Ok(AttachEnd::Detached);
                }
                TermEvent::Resize(c, r) => Some(wire::size_line(c.max(1), r.max(1))),
                ev => wire::encode_event(&ev),
            };
            if let Some(l) = line
                && link.outgoing.send(l.into_bytes()).is_err()
            {
                return Ok(AttachEnd::Ended);
            }
        }
    })();
    crate::term::restore();
    result
}

/// How long one pass of the attach loop waits for the harness's bytes.
const ATTACH_TICK: Duration = Duration::from_millis(10);

/// One pass over the harness's bytes: waits up to `tick` for a chunk, then
/// drains whatever else is queued into `out`. `Ok(false)` once the harness
/// closed the connection (the session ended), so a closed link is never
/// polled again in a spin.
fn pump(incoming: &Receiver<Vec<u8>>, out: &mut impl Write, tick: Duration) -> io::Result<bool> {
    let first = match incoming.recv_timeout(tick) {
        Ok(chunk) => chunk,
        Err(RecvTimeoutError::Timeout) => return Ok(true),
        Err(RecvTimeoutError::Disconnected) => return Ok(false),
    };
    out.write_all(&first)?;
    let mut open = true;
    loop {
        match incoming.try_recv() {
            Ok(chunk) => out.write_all(&chunk)?,
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                open = false;
                break;
            }
        }
    }
    out.flush()?;
    Ok(open)
}

#[cfg(test)]
mod attach_loop {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn attach_leaves_when_the_session_ends() {
        // The harness ended: its side of the link is gone.
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        drop(tx);
        let mut out = Vec::new();
        let t0 = Instant::now();
        assert!(!pump(&rx, &mut out, ATTACH_TICK).unwrap());
        assert!(t0.elapsed() < ATTACH_TICK * 5, "{:?}", t0.elapsed());
        assert!(out.is_empty());

        // Its last bytes still reach the screen before the loop leaves.
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        tx.send(b"bye".to_vec()).unwrap();
        drop(tx);
        let mut out = Vec::new();
        assert!(!pump(&rx, &mut out, ATTACH_TICK).unwrap());
        assert_eq!(out, b"bye");

        // A live, quiet link waits one tick and stays.
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        assert!(pump(&rx, &mut Vec::new(), ATTACH_TICK).unwrap());
        drop(tx);
    }
}

#[cfg(test)]
mod limits {
    use super::*;
    use crate::{PaneAction, attached_refusal};

    #[test]
    fn attached_screens_cannot_answer_steer_or_end_the_session() {
        let answer = PaneAction::Answer {
            ask_id: "a1".into(),
            allow: true,
        };
        assert_eq!(attached_refusal(&answer).as_deref(), Some(ASK_ELSEWHERE));
        // `s` and `p` keep an answer: the first screen's only.
        for project in [false, true] {
            let keep = PaneAction::Remember {
                ask_id: "a1".into(),
                project,
            };
            assert_eq!(attached_refusal(&keep).as_deref(), Some(ASK_ELSEWHERE));
        }
        let confirm = PaneAction::ConfirmRule {
            ask_id: "a1".into(),
        };
        assert_eq!(attached_refusal(&confirm).as_deref(), Some(ASK_ELSEWHERE));
        for a in [
            PaneAction::Exit { interrupted: false },
            PaneAction::Exit { interrupted: true },
            PaneAction::Cancel,
        ] {
            assert!(
                attached_refusal(&a).is_some_and(|w| w.contains("first screen")),
                "{a:?}"
            );
        }
        for cmd in [
            "/mode observe",
            "/effort max",
            "/provider",
            "/model claude-sonnet-5",
            "/auto on",
            "/learn apply 1",
            "/memory forget 2",
            "/gc",
            "/quit",
            "/exit",
            "  /MODE enforce",
            "/permissions",
            "/permissions bash allow",
        ] {
            let why = attached_refusal(&PaneAction::Slash(cmd.into()));
            assert!(
                why.as_deref()
                    .is_some_and(|w| w.ends_with("runs on the first screen only")),
                "{cmd}: {why:?}"
            );
        }
        let pick = PaneAction::ListPick {
            kind: crate::list::ListKind::Resume,
            key: "k".into(),
        };
        assert!(attached_refusal(&pick).is_some());
        let forget = PaneAction::ListKey {
            kind: crate::list::ListKind::Memory,
            key: "k".into(),
            ch: 'x',
        };
        assert!(attached_refusal(&forget).is_some());
        // Typing, reading and harmless commands stay theirs.
        for ok in [
            PaneAction::None,
            PaneAction::Submit("fix the test".into()),
            PaneAction::Slash("/cost".into()),
            PaneAction::Slash("/learn".into()),
            PaneAction::Slash("/memory".into()),
            PaneAction::Slash("/screens".into()),
        ] {
            assert_eq!(attached_refusal(&ok), None, "{ok:?}");
        }
        // `!command` and `/auto`, typed or queued, stay on the first
        // screen; a queued plain line goes in.
        for no in [
            PaneAction::Run("rm -rf build".into()),
            PaneAction::Submit("!ls".into()),
            PaneAction::Submit("/auto on".into()),
            PaneAction::Slash("/auto".into()),
        ] {
            let why = attached_refusal(&no);
            assert!(why.is_some_and(|w| w.contains("first screen")), "{no:?}");
        }
    }

    #[test]
    fn an_attached_screen_reads_the_budget_but_never_changes_it() {
        for cmd in ["/budget 5", "/budget off", "/budget $2.50"] {
            let why = attached_refusal(&PaneAction::Slash(cmd.into()));
            assert!(
                why.as_deref()
                    .is_some_and(|w| w.ends_with("runs on the first screen only")),
                "{cmd}: {why:?}"
            );
        }
        assert_eq!(attached_refusal(&PaneAction::Slash("/budget".into())), None);
    }

    #[test]
    fn attached_screens_cannot_change_the_decision_slot_by_any_decide_form() {
        use crate::{PaneAction, attached_refusal};
        for cmd in [
            "/decide model",
            "/decide model jev-latest",
            "/decide off",
            "/decide delegate",
            "/decide delegate low",
            "/decide confirm",
        ] {
            let why = attached_refusal(&PaneAction::Slash(cmd.into()));
            assert!(
                why.as_deref().is_some_and(|w| w.contains("first screen")),
                "{cmd}: {why:?}"
            );
        }
        // The list's pick too.
        assert!(attached_refusal(&PaneAction::DecisionPick(Some("jev-latest".into()))).is_some());
        assert!(attached_refusal(&PaneAction::DecisionPick(None)).is_some());
        // Asking is fine anywhere, a question that starts with a slot word too.
        for cmd in [
            "/decide",
            "/decide test",
            "/decide off the record? | yes/no",
        ] {
            assert_eq!(
                attached_refusal(&PaneAction::Slash(cmd.into())),
                None,
                "{cmd}"
            );
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::Paragraph;
    use std::io::Read;
    use std::time::Instant;

    fn short_tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("gr")
            .tempdir_in("/tmp")
            .unwrap()
    }

    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !f() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A fake screen: connects, says its size, and collects what the
    /// harness draws.
    struct Fake {
        tx: std::os::unix::net::UnixStream,
        got: Arc<Mutex<Vec<u8>>>,
    }

    impl Fake {
        fn attach(dir: &Path, id: Uuid, cols: u16, rows: u16) -> Fake {
            Fake::attach_with(dir, id, &wire::hello_line(cols, rows))
        }

        fn attach_with(dir: &Path, id: Uuid, hello: &str) -> Fake {
            let mut s = wire::connect(dir, id).unwrap();
            // A refused peer may be closed before this lands.
            let _ = s.write_all(hello.as_bytes());
            let mut r = s.try_clone().unwrap();
            let got = Arc::new(Mutex::new(Vec::new()));
            let sink = got.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = r.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    sink.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            });
            Fake { tx: s, got }
        }

        fn send(&mut self, ev: &TermEvent) {
            self.tx
                .write_all(wire::encode_event(ev).unwrap().as_bytes())
                .unwrap();
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.got.lock().unwrap()).into_owned()
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.tx.shutdown(std::net::Shutdown::Both);
        }
    }

    fn start() -> (tempfile::TempDir, PathBuf, Uuid, Arc<Screens>) {
        let tmp = short_tmp();
        let dir = tmp.path().join("run");
        let id = Uuid::new_v4();
        let s = Arc::new(Screens::start_in(&dir, id).unwrap());
        (tmp, dir, id, s)
    }

    #[test]
    fn two_screens_attach_and_the_smallest_size_wins() {
        let (_tmp, dir, id, screens) = start();
        let mut term =
            Terminal::new(Multi::new(TestBackend::new(120, 40), Some(screens.clone()))).unwrap();
        let a = Fake::attach(&dir, id, 100, 50);
        let b = Fake::attach(&dir, id, 150, 30);
        until("two screens", || screens.count() == 2);
        assert!(screens.take_changed());
        let size = term.backend().size().unwrap();
        assert_eq!((size.width, size.height), (100, 30));
        term.clear().unwrap();
        term.draw(|f| f.render_widget(Paragraph::new("hello_screens"), f.area()))
            .unwrap();
        assert_eq!(term.get_frame().area().width, 100);
        until("both drawn", || {
            a.text().contains("hello_screens") && b.text().contains("hello_screens")
        });
        // The query sees the harness's own terminal and both screens.
        let mut q = wire::query_screens(&dir, id).unwrap();
        // The two screens' handshakes race: their order is either.
        q[1..].sort();
        assert_eq!(q, vec![(120, 40), (100, 50), (150, 30)]);
        // One leaves: the size grows back on its own.
        drop(b);
        until("one screen", || {
            screens.drain();
            screens.count() == 1
        });
        let size = term.backend().size().unwrap();
        assert_eq!((size.width, size.height), (100, 40));
    }

    #[test]
    fn a_rebind_keeps_attached_screens_and_answers_under_the_new_id_only() {
        let (_tmp, dir, old, screens) = start();
        let mut term =
            Terminal::new(Multi::new(TestBackend::new(120, 40), Some(screens.clone()))).unwrap();
        let a = Fake::attach(&dir, old, 100, 30);
        until("attached", || screens.count() == 1);
        let new = Uuid::new_v4();
        screens.rebind(new).unwrap();
        assert_eq!(screens.short_id(), new.to_string()[..8]);
        assert_eq!(screens.path(), wire::socket_path(&dir, new));
        // The old id is gone (nothing stale to sweep), the new one answers.
        assert!(!wire::exists(&dir, old));
        assert!(wire::connect(&dir, old).is_err());
        assert_eq!(wire::scan(&dir).0, vec![new]);
        assert!(wire::query_screens(&dir, new).is_some());
        // The screen attached before the rebind is still drawn to, and a
        // second one attaches under the new id.
        let b = Fake::attach(&dir, new, 90, 25);
        until("two screens", || screens.count() == 2);
        term.clear().unwrap();
        term.draw(|f| f.render_widget(Paragraph::new("after_clear"), f.area()))
            .unwrap();
        until("both drawn", || {
            a.text().contains("after_clear") && b.text().contains("after_clear")
        });
        // Rebinding to the same id changes nothing.
        screens.rebind(new).unwrap();
        assert_eq!(wire::scan(&dir).0, vec![new]);
        // The socket goes with the harness.
        drop(term);
        drop(screens);
        assert!(!wire::exists(&dir, new));
    }

    #[test]
    fn a_connect_during_a_rebind_is_served_or_refused_cleanly() {
        use std::sync::Barrier;
        let (_tmp, dir, old, screens) = start();
        let new = Uuid::new_v4();
        // Parks the rebind with the new socket serving and the old one
        // not yet retired.
        let (parked, release) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
        let rebinding = {
            let (screens, parked, release) = (screens.clone(), parked.clone(), release.clone());
            std::thread::spawn(move || {
                REBIND_PAUSE.with(|p| {
                    *p.borrow_mut() = Some(Box::new(move || {
                        parked.wait();
                        release.wait();
                    }))
                });
                screens.rebind(new)
            })
        };
        parked.wait();
        // Mid-rebind both paths answer.
        assert!(
            wire::query_screens(&dir, new).is_some(),
            "the new path serves"
        );
        assert!(
            wire::query_screens(&dir, old).is_some(),
            "the old path serves"
        );
        // A peer that connected to the old path just before it is retired.
        let racer = wire::connect(&dir, old).expect("the old path is still there");
        release.wait();
        rebinding.join().unwrap().expect("rebind");
        // That peer is served or refused cleanly: its read ends, never hangs.
        // macOS refuses the timeout on a socket its peer already closed:
        // that is the refused case.
        let mut racer = racer;
        if wire::set_read_timeout(&racer, Some(Duration::from_secs(2))).is_ok() {
            racer.write_all(wire::query_line().as_bytes()).ok();
            let mut buf = [0u8; 256];
            if let Err(e) = std::io::Read::read(&mut racer, &mut buf) {
                assert!(
                    !matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ),
                    "it hung"
                );
            }
        }
        // Afterwards: the old path is gone, the new one answers, the loop lives.
        assert!(wire::connect(&dir, old).is_err());
        assert!(wire::query_screens(&dir, new).is_some());
        assert!(wire::query_screens(&dir, new).is_some());
        assert_eq!(wire::scan(&dir).0, vec![new]);
    }

    #[test]
    fn a_failed_rebind_leaves_the_old_socket_serving() {
        let (_tmp, dir, old, screens) = start();
        let new = Uuid::new_v4();
        // Nothing can bind where a folder already stands.
        std::fs::create_dir(wire::socket_path(&dir, new)).unwrap();
        assert!(screens.rebind(new).is_err());
        assert_eq!(screens.path(), wire::socket_path(&dir, old));
        assert!(wire::query_screens(&dir, old).is_some(), "still served");
        assert!(wire::query_screens(&dir, old).is_some(), "and again");
    }

    #[test]
    fn input_from_a_screen_reaches_the_harness_and_detach_never_does() {
        let (_tmp, dir, id, screens) = start();
        let mut a = Fake::attach(&dir, id, 80, 24);
        until("attached", || screens.count() == 1);
        let key = TermEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        a.send(&key);
        a.tx.write_all(wire::size_line(70, 20).as_bytes()).unwrap();
        let mut got = Vec::new();
        until("the key", || {
            got.extend(screens.drain());
            !got.is_empty() && screens.sizes() == vec![(70, 20)]
        });
        assert_eq!(got, vec![key.clone()]);
        // Ctrl-\: the screen leaves; the key never reaches the harness.
        a.send(&TermEvent::Key(KeyEvent::new(
            KeyCode::Char('\\'),
            KeyModifiers::CONTROL,
        )));
        until("detached", || {
            got.extend(screens.drain());
            screens.count() == 0
        });
        assert_eq!(got, vec![key]);
    }

    #[test]
    fn ctrl_c_on_an_attached_screen_detaches_it_and_never_reaches_the_harness() {
        let (_tmp, dir, id, screens) = start();
        let mut a = Fake::attach(&dir, id, 80, 24);
        until("attached", || screens.count() == 1);
        a.send(&TermEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        let mut got = Vec::new();
        until("detached", || {
            got.extend(screens.drain());
            screens.count() == 0
        });
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn a_process_working_in_the_workspace_is_refused_as_a_screen() {
        let tmp = short_tmp();
        let dir = tmp.path().join("run");
        let id = Uuid::new_v4();
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        // This test process plays a peer (not the harness) working in the
        // workspace.
        let l = Listener::bind(&dir, id).unwrap().with_guard(wire::Guard {
            harness_pid: u32::MAX - 7,
            workspace: Some(cwd),
            own_exe: None,
        });
        let screens = Screens::serve(l, id).unwrap();
        let _a = Fake::attach(&dir, id, 80, 24);
        until("refused", || screens.refused() == 1);
        assert_eq!(screens.count(), 0);
        // A query only reads sizes: answered.
        assert!(wire::query_screens(&dir, id).is_some());
    }

    /// A harness whose every peer is its descendant (as the launcher it
    /// grew into and that launcher's tile are), parents found by `parent`.
    fn grown(parent: fn(u32) -> Option<u32>) -> (tempfile::TempDir, PathBuf, Uuid, Screens) {
        let tmp = short_tmp();
        let dir = tmp.path().join("run");
        let id = Uuid::new_v4();
        let l = Listener::bind(&dir, id).unwrap();
        let s = Screens::serve_as(l, id, Some(|_| true), parent).unwrap();
        (tmp, dir, id, s)
    }

    /// This test process plays the launcher and, as its own parent, the
    /// tile the launcher started.
    fn me() -> u32 {
        std::process::id()
    }

    /// The flood tests count the process's descriptors: one at a time.
    static FLOOD: Mutex<()> = Mutex::new(());

    fn open_fds() -> usize {
        std::fs::read_dir("/dev/fd").map_or(0, |d| d.count())
    }

    /// One raw connection, retried only while the connect itself fails
    /// (the listen queue is full): the harness sees exactly one peer.
    fn connect_once(dir: &Path, id: Uuid) -> std::os::unix::net::UnixStream {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match std::os::unix::net::UnixStream::connect(wire::socket_path(dir, id)) {
                Ok(s) => return s,
                Err(e) => {
                    assert!(Instant::now() < end, "connect: {e}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// Connects, retrying while the listen queue is full.
    fn connect_retry(dir: &Path, id: Uuid) -> wire::Stream {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match wire::connect(dir, id) {
                Ok(s) => return s,
                Err(e) => {
                    assert!(Instant::now() < end, "connect: {e}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// 300 silent connections from the harness's own descendants (a
    /// tool child) are closed in the accept loop, before any handshake
    /// thread: the harness keeps its file descriptors and still opens
    /// files, and the loop keeps serving.
    #[test]
    fn silent_descendants_are_closed_at_once_and_files_still_open() {
        let _one = FLOOD.lock().unwrap_or_else(|e| e.into_inner());
        govrun_core::fdlimit::raise_nofile();
        let (_tmp, dir, id, screens) = grown(Some);
        let base = open_fds();
        let peers: Vec<_> = (0..300).map(|_| connect_retry(&dir, id)).collect();
        until("every silent descendant refused", || {
            screens.refused() >= 300
        });
        assert!(
            // Our 300 client ends, plus room for other tests running; the
            // harness's own 300 ends would make it 600.
            open_fds() < base + 300 + 200,
            "{} descriptors open, {base} before",
            open_fds()
        );
        assert!(std::fs::File::open(std::env::current_exe().unwrap()).is_ok());
        drop(peers);
        let _late = connect_retry(&dir, id);
        until("the loop still serves", || screens.refused() >= 301);
    }

    /// Silent peers that are not descendants wait for their first line
    /// at most 16 at a time; the rest are closed at once.
    #[test]
    fn at_most_sixteen_handshakes_wait_and_the_rest_are_closed() {
        let _one = FLOOD.lock().unwrap_or_else(|e| e.into_inner());
        govrun_core::fdlimit::raise_nofile();
        let (_tmp, dir, id, screens) = start();
        let peers: Vec<_> = (0..300).map(|_| connect_retry(&dir, id)).collect();
        until("the extra peers closed", || {
            screens.refused() >= (300 - MAX_PENDING_HELLOS) as u32
        });
        assert!(std::fs::File::open(std::env::current_exe().unwrap()).is_ok());
        drop(peers);
        // Once the waiting ones end, a screen attaches as before.
        let end = Instant::now() + Duration::from_secs(10);
        let mut fakes = Vec::new();
        while screens.count() == 0 {
            assert!(Instant::now() < end, "no screen attached after the flood");
            fakes.push(Fake::attach(&dir, id, 80, 24));
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// From each of `procs` processes that double-fork and `setsid` (no
    /// longer descendants), keeps `per` silent connections to `sock` open
    /// for `secs`, replacing the oldest with a new one every 50 ms so the
    /// waiting handshakes stay full. `false` when python3 is not there.
    fn silent_strangers(sock: &Path, procs: usize, per: usize, secs: u32) -> bool {
        let script = format!(
            "import os,socket,sys,time\n\
             for _ in range({procs}):\n \
              if os.fork()==0:\n  \
               os.setsid()\n  \
               if os.fork()==0:\n   \
                ss=[]; end=time.time()+{secs}\n   \
                while time.time()<end:\n    \
                 s=socket.socket(socket.AF_UNIX)\n    \
                 try: s.connect(sys.argv[1]); ss.append(s)\n    \
                 except OSError: s.close()\n    \
                 if len(ss)>{per}: ss.pop(0).close()\n    \
                 time.sleep(0.05)\n   \
                os._exit(0)\n  \
               os._exit(0)\n \
              os.wait()\n"
        );
        std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(sock)
            .status()
            .is_ok_and(|s| s.success())
    }

    /// A same-user process outside the harness's tree (a tool child that
    /// double-forked) holding 100 silent connections from many pids
    /// cannot starve the owner: a full set of waiting handshakes evicts
    /// the oldest, so the owner's query is answered.
    #[test]
    fn silent_strangers_cannot_starve_the_owners_query() {
        let _one = FLOOD.lock().unwrap_or_else(|e| e.into_inner());
        govrun_core::fdlimit::raise_nofile();
        let (_tmp, dir, id, screens) = start();
        let sock = wire::socket_path(&dir, id);
        if !silent_strangers(&sock, 50, 2, 6) {
            eprintln!("python3 not available: skipped");
            return;
        }
        until("the strangers connect", || screens.accepted() >= 200);
        for _ in 0..5 {
            assert!(
                wire::query_screens(&dir, id).is_some(),
                "the owner's query was starved"
            );
        }
    }

    /// At most two handshakes wait per peer process: the third and later
    /// from one pid are closed at once.
    #[test]
    fn one_process_holds_at_most_two_waiting_handshakes() {
        let _one = FLOOD.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, dir, id, screens) = start();
        let _peers: Vec<_> = (0..5).map(|_| connect_retry(&dir, id)).collect();
        until("three closed", || screens.refused() >= 3);
        assert_eq!(screens.evicted(), 0);
    }

    /// Refusals yield: a flood of refused connections cannot spin the
    /// accept loop.
    #[test]
    fn a_refusal_flood_does_not_spin_the_accept_loop() {
        let _one = FLOOD.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, dir, id, screens) = grown(Some);
        let stop = Arc::new(AtomicBool::new(false));
        let flooders: Vec<_> = (0..4)
            .map(|_| {
                let (dir, stop) = (dir.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        let _ = wire::connect(&dir, id);
                    }
                })
            })
            .collect();
        // The flood is under way (a loaded host may take a while), then
        // the accepts are counted over 2 s, at the same rate cap as ever.
        until("the flood reaching the loop", || screens.accepted() > 0);
        let before = screens.accepted();
        std::thread::sleep(Duration::from_secs(2));
        let n = screens.accepted() - before;
        stop.store(true, Ordering::Release);
        for f in flooders {
            let _ = f.join();
        }
        assert!(n > 0 && n < 1_000_000, "{n} accepts in 2 s");
    }

    /// Refused and evicted peers are noted at most once a minute, with
    /// the count, never once per connection.
    #[test]
    fn refusals_are_noted_once_a_minute() {
        let (_tmp, dir, id, screens) = grown(Some);
        let t0 = Instant::now();
        assert_eq!(screens.take_note(t0), None);
        // One connection each, retried only while none is made: the
        // checked connect retries after a refusal, which is one more.
        let _a = connect_once(&dir, id);
        let _b = connect_once(&dir, id);
        until("two refused", || screens.refused() >= 2);
        let note = screens.take_note(t0).unwrap();
        assert!(note.contains("2 peer(s) refused"), "{note}");
        let _c = connect_once(&dir, id);
        until("three refused", || screens.refused() >= 3);
        assert_eq!(screens.take_note(t0 + Duration::from_secs(30)), None);
        let note = screens.take_note(t0 + Duration::from_secs(61)).unwrap();
        assert!(note.contains("1 peer(s) refused"), "{note}");
    }

    #[test]
    fn a_descendant_without_the_launchers_vouch_is_refused() {
        let (_tmp, dir, id, screens) = grown(Some);
        let _a = Fake::attach(&dir, id, 80, 24);
        until("screen refused", || screens.refused() == 1);
        assert!(wire::query_screens(&dir, id).is_none(), "no query either");
        until("query refused", || screens.refused() == 2);
        assert_eq!(screens.count(), 0);
    }

    #[test]
    fn the_launcher_vouches_once_and_its_tile_is_the_first_screen() {
        let (_tmp, dir, id, screens) = grown(Some);
        // A wrong token spends the claim: the right one after it is no use.
        screens.expect_first("t0k3n".into(), me());
        assert!(!wire::vouch(&dir, id, "nope").unwrap());
        assert!(!wire::vouch(&dir, id, "t0k3n").unwrap());
        let _w = Fake::attach(&dir, id, 80, 24);
        until("no first screen", || screens.refused() == 3);
        assert_eq!(screens.count(), 0);
        // Afresh: the right token, then the launcher's tile.
        screens.expect_first("t0k3n".into(), me());
        assert!(wire::vouch(&dir, id, "t0k3n").unwrap());
        let mut a = Fake::attach(&dir, id, 80, 24);
        until("first screen", || screens.count() == 1);
        assert!(screens.first_attached());
        // Its Ctrl-C reaches the session, tagged as the first screen's.
        let ctrl_c = TermEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        a.send(&ctrl_c);
        let mut got = Vec::new();
        until("ctrl-c", || {
            got.extend(screens.drain_tagged());
            !got.is_empty()
        });
        assert_eq!(got, vec![(true, ctrl_c)]);
        assert_eq!(screens.count(), 1, "still attached");
        // One first screen: the next is refused, and so is a second vouch.
        let _b = Fake::attach(&dir, id, 80, 24);
        until("one first screen", || screens.refused() == 4);
        // Under full-workspace load the socket can still be closing the
        // refused attach when the vouch connects: a not-connected answer
        // is retried, a refusal is the result.
        let mut vouched = None;
        for _ in 0..20 {
            match wire::vouch(&dir, id, "t0k3n") {
                Ok(v) => {
                    vouched = Some(v);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotConnected => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => panic!("vouch: {e}"),
            }
        }
        assert_eq!(vouched, Some(false), "a second vouch is refused");
        assert_eq!(screens.count(), 1);
    }

    #[test]
    fn a_vouch_from_another_process_or_after_the_wait_is_refused() {
        let (_tmp, dir, id, screens) = grown(Some);
        // The token, but not from the launcher's own process.
        screens.expect_first("t0k3n".into(), me().wrapping_add(1));
        assert!(!wire::vouch(&dir, id, "t0k3n").unwrap());
        // The right process and token, too late.
        screens.expect_first_until("t0k3n".into(), me(), std::time::Instant::now());
        std::thread::sleep(Duration::from_millis(20));
        assert!(!wire::vouch(&dir, id, "t0k3n").unwrap());
        // Forgotten (the launcher ended): nothing to vouch for.
        screens.expect_first("t0k3n".into(), me());
        screens.forget_first();
        assert!(!wire::vouch(&dir, id, "t0k3n").unwrap());
        assert_eq!(screens.count(), 0);
    }

    #[test]
    fn a_screen_the_launcher_did_not_start_is_refused_after_its_vouch() {
        // Every peer's parent is pid 1: never the launcher.
        let (_tmp, dir, id, screens) = grown(|_| Some(1));
        screens.expect_first("t0k3n".into(), me());
        assert!(wire::vouch(&dir, id, "t0k3n").unwrap());
        let _a = Fake::attach(&dir, id, 80, 24);
        until("refused", || screens.refused() == 1);
        assert_eq!(screens.count(), 0);
    }

    #[test]
    fn an_attached_screen_cannot_grow_the_owners_terminal() {
        use crate::{PaneAction, attached_refusal};
        let why = attached_refusal(&PaneAction::Slash("/launcher".into()));
        assert_eq!(
            why.as_deref(),
            Some("/launcher runs on the first screen only")
        );
    }

    #[test]
    fn the_socket_goes_with_the_harness() {
        let (_tmp, dir, id, screens) = start();
        assert!(wire::exists(&dir, id));
        drop(screens);
        assert!(!wire::exists(&dir, id));
    }

    #[test]
    fn a_peer_of_another_user_is_refused_and_never_a_screen() {
        let tmp = short_tmp();
        let dir = tmp.path().join("run");
        let id = Uuid::new_v4();
        let l = Listener::bind_for(&dir, id, wire::current_uid().wrapping_add(1)).unwrap();
        let screens = Screens::serve(l, id).unwrap();
        let _a = Fake::attach(&dir, id, 80, 24);
        until("refused", || screens.refused() == 1);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(screens.count(), 0);
    }

    #[test]
    fn losing_its_own_terminal_keeps_drawing_to_the_screens() {
        let (_tmp, dir, id, screens) = start();
        let mut m = Multi::new(TestBackend::new(50, 10), Some(screens.clone()));
        let a = Fake::attach(&dir, id, 60, 12);
        until("attached", || screens.count() == 1);
        m.lose_local();
        assert!(m.local_lost());
        let size = m.size().unwrap();
        assert_eq!((size.width, size.height), (60, 12));
        let mut term = Terminal::new(m).unwrap();
        term.draw(|f| f.render_widget(Paragraph::new("still_here"), f.area()))
            .unwrap();
        until("drawn", || a.text().contains("still_here"));
    }

    #[test]
    fn screens_lines_name_every_terminal() {
        let l = screens_lines(Some((120, 40)), &[(100, 30)], Some("1a2b3c4d"));
        assert_eq!(l[0], "2 screens");
        assert_eq!(l[1], "· this terminal 120x40");
        assert_eq!(l[2], "· attached 1 100x30");
        assert!(l[3].contains("govrun attach 1a2b3c4d"));
        let l = screens_lines(Some((80, 24)), &[], None);
        assert_eq!(l[0], "1 screen");
        assert!(l.last().unwrap().starts_with("no session socket"));
        assert_eq!(smallest([(3, 9), (7, 2)].into_iter()), Some((3, 2)));
    }
}

#[cfg(test)]
mod mcp_refusal_tests {
    #[test]
    fn attached_screens_cannot_add_or_remove_servers() {
        for line in [
            "/mcp test docs",
            "/mcp add docs --url https://docs.example/mcp",
            "/mcp add notes npx srv",
            "/mcp remove docs",
            "/mcp enable docs",
            "/mcp disable docs",
        ] {
            let verb = line.split_whitespace().nth(1).unwrap();
            assert_eq!(
                super::refused_slash(line),
                Some(format!("/mcp {verb}")),
                "{line}"
            );
            let a = crate::pane::PaneAction::Slash(line.to_string());
            assert!(
                crate::attached_refusal(&a)
                    .is_some_and(|w| w.ends_with("runs on the first screen only")),
                "{line}"
            );
        }
        // Listing is fine anywhere; the card's keys are picks.
        assert_eq!(super::refused_slash("/mcp"), None);
        let key = crate::pane::PaneAction::ListKey {
            kind: crate::list::ListKind::Mcp,
            key: "docs".into(),
            ch: 'e',
        };
        assert!(crate::attached_refusal(&key).is_some());
    }
}

#[cfg(test)]
mod schedule_refusal_tests {
    #[test]
    fn attached_screens_can_list_schedules_but_not_change_them() {
        for line in [
            "/schedule-task every 5s look",
            "/schedule-task in 1m x",
            "/schedule-task at 09:30 x",
            "/schedule-task stop 1",
            "/schedule-task stop all",
            "/schedule-task resume 1",
        ] {
            assert_eq!(
                super::refused_slash(line).as_deref(),
                Some("/schedule-task"),
                "{line}"
            );
        }
        assert_eq!(super::refused_slash("/schedule-task"), None);
        assert_eq!(super::refused_slash("/schedule-task list"), None);
    }
}
