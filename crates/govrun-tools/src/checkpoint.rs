//! Checkpoints: the bytes a file held before the agent's edit or write
//! tool changed it, kept under `.govrun/checkpoints/<session>/` inside the
//! workspace so the user can take the change back (`/undo`).
//!
//! Each kept pre-image is a file `<n>-<name>` (owner-only); a file the
//! agent created is a `<n>-<name>.new` marker, empty, meaning it did not
//! exist. `index.jsonl` beside them records each checkpoint (the path,
//! when, the size, the file's mode, and the SHA-256 of what the agent
//! wrote, so an undo can tell when someone changed the file since, and of
//! the pre-image, so a pre-image changed on disk is never restored) and
//! each undo. Only the tools write here: shell commands are not
//! checkpointed. A session keeps at most [`CHECKPOINT_CAP`] bytes (pre-
//! images, markers and the index): past that the oldest checkpoints of
//! earlier turns are evicted to make room, never the current turn's. A
//! file that cannot be kept at all (over the per-file cap, or unreadable)
//! is not changed: the tools refuse first. An undo keeps the bytes it
//! replaces as a checkpoint of its own, so an undo can be undone.
//!
//! The index is read as untrusted: a malformed line is skipped and
//! counted, and an undo re-checks the file against the fence's current
//! roots before it writes anything.
//!
//! One process holds a session's folder at a time (a lock file); another
//! keeps no checkpoints for it. On Windows the folder and files take the
//! default ACLs of `.govrun/` (owner-only modes are Unix only).

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::Fence;

/// The most bytes one session's checkpoints take.
pub const CHECKPOINT_CAP: u64 = 64 * 1024 * 1024;

/// The largest file whose pre-image is kept, unless the user's
/// `[checkpoints] max_file_mib` says otherwise.
pub const CHECKPOINT_FILE_CAP: u64 = 64 * 1024 * 1024;

/// What a `.new` marker counts toward the cap (one file system block).
pub const MARKER_BYTES: u64 = 4096;

/// The transcript line when another process holds this session's
/// checkpoints.
pub const HELD_ELSEWHERE: &str =
    "checkpoints: another process holds this session · /undo is off here";

/// The longest sanitised name part of a checkpoint file.
const NAME_MAX: usize = 96;

/// What happened to a change's pre-image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// Kept as checkpoint `n`.
    At(u32),
    /// Not kept: the file is over the per-file cap, or the current
    /// turn's own checkpoints fill the budget (nothing older to evict).
    Cap,
    /// Not kept: another process holds this session's checkpoints.
    Elsewhere,
    /// Not kept: the folder or file could not be written (why).
    Failed(String),
}

/// One checkpoint as the index records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// Its number in the session, from 1.
    pub n: u32,
    /// Seconds since the epoch when it was kept.
    pub at: u64,
    /// The file the agent changed, canonical.
    pub path: PathBuf,
    /// The file as the transcript names it.
    pub shown: String,
    /// False when the agent created the file.
    pub existed: bool,
    /// Bytes of the pre-image.
    pub size: u64,
    /// The user undid it.
    pub undone: bool,
    /// The file's permission bits before the change (Unix).
    pub mode: Option<u32>,
    /// The checkpoint whose undo this entry kept the replaced bytes of
    /// (`undo of #n`): restoring it takes that undo back.
    pub undo_of: Option<u32>,
    /// The group of checkpoints one change kept together (a `patch`):
    /// the number of the group's first checkpoint. `/undo` takes the
    /// whole group back in one step.
    pub group: Option<u32>,
    after_len: u64,
    after_sha256: String,
    after_gone: bool,
    pre_sha256: Option<String>,
    file: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Line {
    Kept {
        n: u32,
        at: u64,
        path: PathBuf,
        shown: String,
        existed: bool,
        size: u64,
        after_len: u64,
        after_sha256: String,
        file: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
        /// SHA-256 of the pre-image (absent in older lines).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pre_sha256: Option<String>,
        /// Kept by the undo of this checkpoint (`undo of #n`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        undo_of: Option<u32>,
        /// The file is absent after the change (an undo that removed it).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        after_gone: bool,
        /// The group it was kept in (the group's first number).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<u32>,
    },
    Undone {
        n: u32,
    },
    /// The change it was kept for failed: not listed.
    Dropped {
        n: u32,
    },
    /// Removed to make room for newer checkpoints: not listed.
    Evicted {
        n: u32,
    },
}

fn allowed(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
}

/// `s` with every character but letters, digits, `.`, `-` and `_` turned
/// into `_`, at most [`NAME_MAX`] characters.
fn sanitise(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| if allowed(c) { c } else { '_' })
        .take(NAME_MAX)
        .collect();
    if out.is_empty() || out.chars().all(|c| c == '.') {
        "file".to_string()
    } else {
        out
    }
}

/// True when `file` is exactly what [`Checkpoints::keep`] names
/// checkpoint `n`: one plain component, `<n>-<sanitised name>`, with
/// `.new` exactly when the file did not exist.
fn valid_file(n: u32, file: &str, existed: bool) -> bool {
    let mut parts = Path::new(file).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return false;
    }
    let Some(rest) = file.strip_prefix(&format!("{n}-")) else {
        return false;
    };
    let name = if existed {
        rest
    } else {
        match rest.strip_suffix(".new") {
            Some(x) => x,
            None => return false,
        }
    };
    !name.is_empty()
        && name.chars().count() <= NAME_MAX
        && name.chars().all(allowed)
        && !name.chars().all(|c| c == '.')
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Opens `path` new and owner-only (0600 on Unix); an existing file or a
/// link at that name fails rather than being followed.
fn create_private(path: &Path) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// The permission bits of `path` (Unix), else `None`.
fn mode_of(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .ok()
            .map(|m| m.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Takes the session's lock file: `flock` on Unix (released when the
/// process ends), on Windows a file created new with this process's id
/// and held open without delete sharing (a crashed holder's file can be
/// removed, a live one's cannot). `None` when another holder has it.
fn take_lock(path: &Path) -> Option<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .ok()?;
        // SAFETY: `f` is an open descriptor for the call's duration.
        let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        (r == 0).then_some(f)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A stale file from a holder that ended goes; a live holder's
        // open handle (no delete sharing) keeps it.
        let _ = std::fs::remove_file(path);
        const FILE_SHARE_READ: u32 = 1;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .ok()?;
        let _ = write!(f, "{}", std::process::id());
        Some(f)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// The lock files this process holds, by checkpoint folder, for its life.
fn held() -> &'static Mutex<HashMap<PathBuf, std::fs::File>> {
    static HELD: OnceLock<Mutex<HashMap<PathBuf, std::fs::File>>> = OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// The checkpoint folder of `session` in `workspace`.
pub fn checkpoints_dir(workspace: &Path, session: &str) -> PathBuf {
    workspace
        .join(".govrun")
        .join("checkpoints")
        .join(sanitise(session))
}

/// Removes the checkpoint folders whose session log is gone (the session
/// was pruned) and that nothing changed for `min_age` (a session running
/// elsewhere keeps its own); the number removed. A link is never
/// followed.
pub fn prune_orphans(workspace: &Path, min_age: std::time::Duration) -> usize {
    let root = workspace.join(".govrun").join("checkpoints");
    let sessions = workspace.join(".govrun").join("sessions");
    match std::fs::symlink_metadata(&root) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
        _ => return 0,
    }
    let Ok(dir) = std::fs::read_dir(&root) else {
        return 0;
    };
    let mut n = 0;
    for e in dir.filter_map(Result::ok) {
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let id = e.file_name().to_string_lossy().to_string();
        if sessions.join(format!("{id}.jsonl")).exists() {
            continue;
        }
        let young = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_none_or(|age| age < min_age);
        if young {
            continue;
        }
        if std::fs::remove_dir_all(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// The turns running on one store (see [`Checkpoints::begin_turn`]).
#[derive(Debug, Default)]
struct Turns {
    active: Vec<(u64, u32)>,
    next_id: u64,
    last_root: u32,
}

/// A running turn on a checkpoint store; it ends when this drops.
#[derive(Debug)]
pub struct TurnMark {
    store: std::sync::Arc<Checkpoints>,
    id: u64,
}

impl Drop for TurnMark {
    fn drop(&mut self) {
        let mut t = self.store.turns.lock().unwrap_or_else(|e| e.into_inner());
        t.active.retain(|(id, _)| *id != self.id);
    }
}

/// One session's checkpoints. Shared by the fence's clones.
#[derive(Debug)]
pub struct Checkpoints {
    workspace: PathBuf,
    session: String,
    dir: PathBuf,
    cap: u64,
    file_cap: u64,
    lock: Mutex<()>,
    /// Another process holds this session's folder: nothing is kept.
    elsewhere: AtomicBool,
    /// The turns running now (the root agent's and its subagents', which
    /// share this store) and where the last root turn began: only
    /// checkpoints older than the oldest running turn are ever evicted.
    turns: Mutex<Turns>,
    /// Checkpoints with an open `/undo` question: never evicted.
    pinned: Mutex<std::collections::HashSet<u32>>,
    /// The eviction note is still to be said (once per session).
    evict_note_due: AtomicBool,
    evict_note_said: AtomicBool,
}

impl Checkpoints {
    /// The checkpoints of `session` in `workspace` (nothing is made until
    /// the first change or [`Checkpoints::claim`]).
    pub fn new(workspace: &Path, session: &str) -> Checkpoints {
        let workspace = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.into());
        Checkpoints {
            dir: checkpoints_dir(&workspace, session),
            session: sanitise(session),
            workspace,
            cap: CHECKPOINT_CAP,
            file_cap: CHECKPOINT_FILE_CAP,
            lock: Mutex::new(()),
            elsewhere: AtomicBool::new(false),
            turns: Mutex::default(),
            pinned: Mutex::default(),
            evict_note_due: AtomicBool::new(false),
            evict_note_said: AtomicBool::new(false),
        }
    }

    /// These checkpoints with another session budget (tests).
    pub fn with_cap(mut self, cap: u64) -> Checkpoints {
        self.cap = cap;
        self
    }

    /// These checkpoints with another per-file cap (`[checkpoints]
    /// max_file_mib`); the session budget grows to hold one such file.
    pub fn with_file_cap(mut self, file_cap: u64) -> Checkpoints {
        self.file_cap = file_cap;
        self.cap = self.cap.max(file_cap);
        self
    }

    /// The largest file whose pre-image can be kept: the per-file cap,
    /// and never more than the whole budget.
    pub fn file_cap(&self) -> u64 {
        self.file_cap.min(self.cap)
    }

    /// The session's budget in bytes.
    pub fn cap(&self) -> u64 {
        self.cap
    }

    /// A turn begins: the checkpoints kept from now on are its own and
    /// are never evicted while it runs, nor are those of any turn still
    /// running (a subagent's turn inside its parent's never moves the
    /// boundary past the parent's). The turn ends when the mark drops.
    pub fn begin_turn(self: &std::sync::Arc<Self>) -> TurnMark {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let start = self.read_index().2 + 1;
        let mut t = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        if t.active.is_empty() {
            t.last_root = start;
        }
        t.next_id += 1;
        let id = t.next_id;
        t.active.push((id, start));
        TurnMark {
            store: self.clone(),
            id,
        }
    }

    /// Checkpoints numbered below this may be evicted: the start of the
    /// oldest running turn, else of the last turn (0 before any: none).
    fn evict_below(&self) -> u32 {
        let t = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        t.active
            .iter()
            .map(|(_, start)| *start)
            .min()
            .unwrap_or(t.last_root)
    }

    /// Keeps checkpoint `n` from eviction while its `/undo` question is
    /// open.
    pub fn pin(&self, n: u32) {
        self.pinned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(n);
    }

    /// The `/undo` question on `n` was answered.
    pub fn unpin(&self, n: u32) {
        self.pinned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&n);
    }

    /// How many checkpoints were evicted to make room, this session.
    pub fn evicted(&self) -> u32 {
        self.read_index().3
    }

    /// The note said once, after the first eviction: undo now reaches only
    /// the most recent changes within the budget.
    pub fn take_evict_note(&self) -> Option<String> {
        if self.evict_note_due.swap(false, Ordering::Relaxed)
            && !self.evict_note_said.swap(true, Ordering::Relaxed)
        {
            Some(evict_note(self.cap))
        } else {
            None
        }
    }

    /// The session these checkpoints belong to.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// The folder holding them.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Takes this session's folder for this process (once; later calls
    /// answer from memory). False when another process holds it: this
    /// process then keeps no checkpoints and cannot undo.
    pub fn claim(&self) -> bool {
        if self.elsewhere.load(Ordering::Relaxed) {
            return false;
        }
        let mut map = held().lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(&self.dir) {
            return true;
        }
        if self.ensure_dir().is_err() {
            // Not a holder question: the keep that follows says why.
            return true;
        }
        match take_lock(&self.dir.join(".lock")) {
            Some(f) => {
                map.insert(self.dir.clone(), f);
                true
            }
            None => {
                self.elsewhere.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    /// True once [`Checkpoints::claim`] found another holder.
    pub fn held_elsewhere(&self) -> bool {
        self.elsewhere.load(Ordering::Relaxed)
    }

    /// Makes `.govrun/checkpoints/<session>` (0700), refusing a link or a
    /// file at any step, so nothing lands outside the workspace. The
    /// checkpoints folder ignores itself for git.
    fn ensure_dir(&self) -> io::Result<()> {
        let mut p = self.workspace.clone();
        for part in [".govrun", "checkpoints", self.session.as_str()] {
            p.push(part);
            match std::fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                    return Err(io::Error::other(format!(
                        "{} is a link or not a folder",
                        p.display()
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::DirBuilderExt;
                        std::fs::DirBuilder::new().mode(0o700).create(&p)?;
                    }
                    #[cfg(not(unix))]
                    std::fs::DirBuilder::new().create(&p)?;
                    let m = std::fs::symlink_metadata(&p)?;
                    if m.file_type().is_symlink() || !m.is_dir() {
                        return Err(io::Error::other(format!(
                            "{} is a link or not a folder",
                            p.display()
                        )));
                    }
                    if part == "checkpoints"
                        && let Ok(mut f) = create_private(&p.join(".gitignore"))
                    {
                        let _ = f.write_all(b"*\n");
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn index(&self) -> PathBuf {
        self.dir.join("index.jsonl")
    }

    /// Appends one index line and syncs it, after repairing a tail a crash
    /// left: a complete line missing its newline gets it, a fragment is
    /// cut (so the next line is never glued to it).
    fn append(&self, line: &Line) -> io::Result<()> {
        let path = self.index();
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(io::Error::other("the checkpoint index is a link"));
        }
        let mut o = std::fs::OpenOptions::new();
        o.create(true).read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut f = o.open(&path)?;
        repair_tail(&mut f, &path)?;
        let mut text = serde_json::to_string(line).map_err(io::Error::other)?;
        text.push('\n');
        f.write_all(text.as_bytes())?;
        f.sync_all()
    }

    /// The index read as untrusted: the checkpoints kept and not dropped
    /// or evicted, oldest first, the number of lines skipped as malformed,
    /// the highest number used, and how many were evicted.
    fn read_index(&self) -> (Vec<Checkpoint>, usize, u32, u32) {
        let Ok(bytes) = std::fs::read(self.index()) else {
            return (Vec::new(), 0, 0, 0);
        };
        let mut out: Vec<Checkpoint> = Vec::new();
        let mut skipped = 0;
        let mut top = 0;
        let mut evicted = 0;
        let lines = bytes
            .split(|&b| b == b'\n')
            .filter(|l| !l.iter().all(u8::is_ascii_whitespace));
        for l in lines {
            match serde_json::from_slice::<Line>(l) {
                Ok(Line::Kept {
                    n,
                    at,
                    path,
                    shown,
                    existed,
                    size,
                    after_len,
                    after_sha256,
                    file,
                    mode,
                    pre_sha256,
                    undo_of,
                    after_gone,
                    group,
                }) if n >= 1
                    && path.is_absolute()
                    && valid_file(n, &file, existed)
                    && is_sha256(&after_sha256)
                    && pre_sha256.as_deref().is_none_or(is_sha256)
                    && (existed || size == 0)
                    && mode.is_none_or(|m| m <= 0o7777)
                    && group.is_none_or(|g| g >= 1 && g <= n)
                    && !out.iter().any(|c| c.n == n) =>
                {
                    top = top.max(n);
                    out.push(Checkpoint {
                        n,
                        at,
                        path,
                        shown,
                        existed,
                        size,
                        undone: false,
                        mode,
                        undo_of,
                        group,
                        after_len,
                        after_sha256,
                        after_gone,
                        pre_sha256,
                        file,
                    });
                }
                Ok(Line::Undone { n }) => {
                    top = top.max(n);
                    if let Some(c) = out.iter_mut().find(|c| c.n == n) {
                        c.undone = true;
                    }
                }
                Ok(Line::Dropped { n }) => {
                    top = top.max(n);
                    out.retain(|c| c.n != n);
                }
                Ok(Line::Evicted { n }) => {
                    top = top.max(n);
                    let before = out.len();
                    out.retain(|c| c.n != n);
                    if out.len() < before {
                        evicted += 1;
                    }
                }
                _ => skipped += 1,
            }
        }
        (out, skipped, top, evicted)
    }

    /// Every checkpoint kept and not dropped, oldest first.
    pub fn list(&self) -> Vec<Checkpoint> {
        self.read_index().0
    }

    /// Index lines skipped as malformed (a transcript note names them).
    pub fn skipped(&self) -> usize {
        self.read_index().1
    }

    /// Bytes the checkpoints take: pre-images, a block per `.new` marker,
    /// and the index itself.
    pub fn used(&self) -> u64 {
        let index = std::fs::metadata(self.index()).map_or(0, |m| m.len());
        self.list()
            .iter()
            .map(|c| if c.existed { c.size } else { MARKER_BYTES })
            .sum::<u64>()
            + index
    }

    /// Keeps `before` (`None`: the file did not exist) as the pre-image
    /// of `path`, which the agent is about to set to `after`. When the
    /// budget is full, the oldest checkpoints of earlier turns are evicted
    /// to make room; [`Kept::Cap`] when the file is over the per-file cap
    /// or only the current turn's checkpoints are left.
    pub fn keep(&self, path: &Path, shown: &str, before: Option<&[u8]>, after: &[u8]) -> Kept {
        if !self.claim() {
            return Kept::Elsewhere;
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.keep_locked(path, shown, before, Some(after), None, None)
    }

    /// [`Checkpoints::keep`] for one file of a change that spans several
    /// (a `patch`): every file kept with the same `group` is one entry for
    /// `/checkpoints` and one step for `/undo`. Pass `None` for the first
    /// file; it is set to the group's id once that file is kept. `after:
    /// None` means the change removes the file.
    pub fn keep_in(
        &self,
        path: &Path,
        shown: &str,
        before: Option<&[u8]>,
        after: Option<&[u8]>,
        group: &mut Option<u32>,
    ) -> Kept {
        if !self.claim() {
            return Kept::Elsewhere;
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.keep_locked(path, shown, before, after, None, Some(group))
    }

    /// [`Checkpoints::keep`] with the lock held; `after: None` means the
    /// change leaves no file, `undo_of` marks an undo's own checkpoint.
    fn keep_locked(
        &self,
        path: &Path,
        shown: &str,
        before: Option<&[u8]>,
        after: Option<&[u8]>,
        undo_of: Option<u32>,
        group: Option<&mut Option<u32>>,
    ) -> Kept {
        let size = before.map_or(MARKER_BYTES, |b| b.len() as u64);
        if before.is_some_and(|b| b.len() as u64 > self.file_cap()) || !self.make_room(size) {
            return Kept::Cap;
        }
        if let Err(e) = self.ensure_dir() {
            return Kept::Failed(e.to_string());
        }
        // Numbers are never reused, a dropped one included.
        let n = self.read_index().2 + 1;
        let group = group.map(|g| *g.get_or_insert(n));
        let name = Path::new(shown)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("_");
        let mut file = format!("{n}-{}", sanitise(&name));
        if before.is_none() {
            file.push_str(".new");
        }
        // The pre-image is on disk (synced) before the index names it, and
        // the index line is synced before the change goes ahead.
        let written = create_private(&self.dir.join(&file)).and_then(|mut f| {
            f.write_all(before.unwrap_or_default())?;
            f.sync_all()
        });
        if let Err(e) = written {
            let _ = std::fs::remove_file(self.dir.join(&file));
            return Kept::Failed(e.to_string());
        }
        let after_bytes = after.unwrap_or_default();
        let line = Line::Kept {
            n,
            at: now_secs(),
            path: path.to_path_buf(),
            shown: shown.to_string(),
            existed: before.is_some(),
            size: before.map_or(0, |b| b.len() as u64),
            after_len: after_bytes.len() as u64,
            after_sha256: govrun_core::fsutil::sha256_hex(after_bytes),
            file,
            mode: before.and_then(|_| mode_of(path)),
            pre_sha256: before.map(govrun_core::fsutil::sha256_hex),
            undo_of,
            after_gone: after.is_none(),
            group,
        };
        match self.append(&line) {
            Ok(()) => Kept::At(n),
            Err(e) => Kept::Failed(e.to_string()),
        }
    }

    /// Evicts the oldest checkpoints of earlier turns until `size` more
    /// bytes fit the budget; false when they cannot be made to fit.
    fn make_room(&self, size: u64) -> bool {
        if size > self.cap {
            return false;
        }
        loop {
            if self.used().saturating_add(size) <= self.cap {
                return true;
            }
            let below = self.evict_below();
            let pinned = self
                .pinned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let Some(old) = self
                .list()
                .into_iter()
                .find(|c| c.n < below && !pinned.contains(&c.n))
            else {
                return false;
            };
            if self.append(&Line::Evicted { n: old.n }).is_err() {
                return false;
            }
            let _ = std::fs::remove_file(self.dir.join(&old.file));
            self.evict_note_due.store(true, Ordering::Relaxed);
        }
    }

    /// Forgets checkpoint `n`: the change it was kept for did not happen.
    pub fn drop_entry(&self, n: u32) {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.list().into_iter().find(|c| c.n == n).map(|c| c.file);
        if self.append(&Line::Dropped { n }).is_ok()
            && let Some(f) = file
        {
            let _ = std::fs::remove_file(self.dir.join(f));
        }
    }

    /// The `k`-th most recent checkpoint (1 is the newest), or, for
    /// `None`, the newest one not undone yet.
    pub fn pick(&self, k: Option<usize>) -> Result<Checkpoint, String> {
        // The agent's changes only: an undo's own checkpoint is taken back
        // with `/undo u<j>` ([`Checkpoints::pick_undo`]), so a plain undo
        // walks back through the agent's changes.
        let list = collapse(
            self.list()
                .into_iter()
                .filter(|c| c.undo_of.is_none())
                .collect(),
        );
        if list.is_empty() {
            return Err("no file changes to undo in this session".to_string());
        }
        match k {
            None => list
                .iter()
                .rev()
                .find(|c| !c.undone)
                .cloned()
                .ok_or_else(|| "every change of this session is undone already".to_string()),
            Some(0) => Err("undo counts from 1, the most recent change".to_string()),
            Some(k) => {
                let c = list.iter().rev().nth(k - 1).cloned().ok_or_else(|| {
                    format!(
                        "this session has {} file change{}",
                        list.len(),
                        if list.len() == 1 { "" } else { "s" }
                    )
                })?;
                if c.undone {
                    Err(format!(
                        "{} · checkpoint {} is undone already",
                        c.shown, c.n
                    ))
                } else {
                    Ok(c)
                }
            }
        }
    }

    /// The undo's own checkpoint `u<j>`: the `j`-th undo of this session,
    /// oldest first (what `/checkpoints` labels `u1`, `u2`).
    pub fn pick_undo(&self, j: usize) -> Result<Checkpoint, String> {
        let undos = collapse(
            self.list()
                .into_iter()
                .filter(|c| c.undo_of.is_some())
                .collect(),
        );
        if j == 0 {
            return Err("undo entries count from u1".to_string());
        }
        let c = undos.get(j - 1).cloned().ok_or_else(|| match undos.len() {
            0 => "no undo to take back in this session".to_string(),
            n => format!(
                "this session has {n} undo{} (u1 to u{n})",
                if n == 1 { "" } else { "s" }
            ),
        })?;
        if c.undone {
            Err(format!("{} · u{j} is taken back already", c.shown))
        } else {
            Ok(c)
        }
    }

    /// The checkpoints `/undo` takes back together with `c`: every member
    /// of its group not undone yet, newest first, or `c` alone.
    pub fn members(&self, c: &Checkpoint) -> Vec<Checkpoint> {
        let Some(g) = c.group else {
            return vec![c.clone()];
        };
        let mut out: Vec<Checkpoint> = self
            .list()
            .into_iter()
            .filter(|k| k.group == Some(g) && k.undo_of.is_some() == c.undo_of.is_some())
            .filter(|k| !k.undone)
            .collect();
        out.reverse();
        out
    }

    /// Checks `c` before anything reads or writes for it: its file must
    /// be one the agent may change now (the fence's current roots, so a
    /// forgotten `/add-dir` folder is refused), and its pre-image name a
    /// plain file in this folder.
    pub fn verify(&self, c: &Checkpoint, fence: &Fence) -> Result<(), String> {
        let shown = &c.shown;
        if !valid_file(c.n, &c.file, c.existed) {
            return Err(format!(
                "checkpoint {} names no file of its own · not restored",
                c.n
            ));
        }
        let Some(raw) = c.path.to_str() else {
            return Err(format!("{shown}: not a readable path · not restored"));
        };
        match fence.resolve_write(raw) {
            Ok(p) if p == c.path => Ok(()),
            _ => Err(format!(
                "{shown}: outside the folders the agent may change now · not restored"
            )),
        }
    }

    /// True when the file no longer holds what the agent wrote (someone
    /// changed or removed it since): its length and SHA-256 differ, or it
    /// exists where the change left none.
    pub fn changed_since(&self, c: &Checkpoint) -> bool {
        match std::fs::read(&c.path) {
            Ok(b) => {
                c.after_gone
                    || b.len() as u64 != c.after_len
                    || govrun_core::fsutil::sha256_hex(&b) != c.after_sha256
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => !c.after_gone,
            Err(_) => true,
        }
    }

    /// Puts the pre-image back with its mode (or removes a file the agent
    /// created) and records the undo. Nothing is written unless
    /// [`Checkpoints::verify`] passes and the pre-image still has the size
    /// and SHA-256 it was kept with. What the file holds now is kept first
    /// as a checkpoint of its own (`undo of #n`), so the undo can be taken
    /// back.
    pub fn restore(&self, c: &Checkpoint, fence: &Fence) -> Result<(), String> {
        self.restore_in(c, fence, &mut None)
    }

    /// [`Checkpoints::restore`] for one file of a group: the undo's own
    /// checkpoints are kept as one group too, so `/undo u<j>` takes the
    /// whole undo back.
    pub fn restore_in(
        &self,
        c: &Checkpoint,
        fence: &Fence,
        group: &mut Option<u32>,
    ) -> Result<(), String> {
        self.restore_grouped(c, fence, group, c.group.is_some())
    }

    /// [`Checkpoints::restore_in`] for one file of a `/rewind`: the undo's
    /// own checkpoints form one group even when the changes they take back
    /// were kept apart, so one `/undo u<j>` brings the whole rewind back.
    pub fn restore_in_rewind(
        &self,
        c: &Checkpoint,
        fence: &Fence,
        group: &mut Option<u32>,
    ) -> Result<(), String> {
        self.restore_grouped(c, fence, group, true)
    }

    /// The number the next checkpoint kept will get: where a turn that
    /// begins now starts.
    pub fn next_number(&self) -> u32 {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.read_index().2 + 1
    }

    fn restore_grouped(
        &self,
        c: &Checkpoint,
        fence: &Fence,
        group: &mut Option<u32>,
        grouped: bool,
    ) -> Result<(), String> {
        if !self.claim() {
            return Err(HELD_ELSEWHERE.to_string());
        }
        self.verify(c, fence)?;
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let shown = &c.shown;
        if std::fs::symlink_metadata(&c.path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("{shown} is a link now · not restored"));
        }
        // The folder must still be where it was: no link swapped in.
        let parent = c
            .path
            .parent()
            .ok_or_else(|| format!("{shown}: no folder"))?;
        match std::fs::canonicalize(parent) {
            Ok(p) if p == parent => {}
            Ok(_) => {
                return Err(format!(
                    "{shown}: its folder moved behind a link · not restored"
                ));
            }
            Err(_) if c.existed => {
                return Err(format!("{shown}: its folder is gone · not restored"));
            }
            Err(_) => {}
        }
        // The pre-image, checked against what was kept before it is used.
        let pre = if c.existed {
            let file = self.dir.join(&c.file);
            if std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(format!("checkpoint {} is a link · not restored", c.n));
            }
            let bytes =
                std::fs::read(&file).map_err(|e| format!("checkpoint {} unreadable: {e}", c.n))?;
            let sha_ok = c
                .pre_sha256
                .as_ref()
                .is_none_or(|h| *h == govrun_core::fsutil::sha256_hex(&bytes));
            if bytes.len() as u64 != c.size || !sha_ok {
                return Err(format!(
                    "checkpoint {} does not match what was kept · not restored",
                    c.n
                ));
            }
            Some(bytes)
        } else {
            None
        };
        // What the file holds now, kept so this undo can be undone.
        let now = match std::fs::symlink_metadata(&c.path) {
            Ok(m) if m.is_dir() => {
                return Err(format!("{shown} is a folder now · not restored"));
            }
            Ok(m) if m.len() > self.file_cap() => {
                return Err(format!(
                    "{shown} is over the checkpoint cap now, so this undo could not be taken back · not restored"
                ));
            }
            Ok(_) => Some(std::fs::read(&c.path).map_err(|e| {
                format!("{shown} cannot be read ({e}), so this undo could not be taken back · not restored")
            })?),
            Err(_) => None,
        };
        let back = match self.keep_locked(
            &c.path,
            shown,
            now.as_deref(),
            pre.as_deref(),
            Some(c.n),
            grouped.then_some(group),
        ) {
            Kept::At(n) => n,
            Kept::Cap => {
                return Err(format!(
                    "{shown}: the checkpoints of this turn fill the budget, so this undo could not be taken back · not restored"
                ));
            }
            Kept::Elsewhere => return Err(HELD_ELSEWHERE.to_string()),
            Kept::Failed(why) => {
                return Err(format!(
                    "{shown}: its current bytes could not be kept ({why}) · not restored"
                ));
            }
        };
        let done = match &pre {
            Some(bytes) => {
                crate::tools::atomic_write(&c.path, bytes).map_err(|e| format!("{shown}: {e}"))
            }
            None if now.is_some() => {
                std::fs::remove_file(&c.path).map_err(|e| format!("{shown}: {e}"))
            }
            None => Ok(()),
        };
        if let Err(why) = done {
            // Nothing changed: the undo's own checkpoint goes too.
            if self.append(&Line::Dropped { n: back }).is_ok() {
                let file = self
                    .list()
                    .into_iter()
                    .find(|k| k.n == back)
                    .map(|k| k.file);
                if let Some(f) = file {
                    let _ = std::fs::remove_file(self.dir.join(f));
                }
            }
            return Err(why);
        }
        let recorded = self
            .append(&Line::Undone { n: c.n })
            .map_err(|e| format!("undo of {shown} done but not recorded: {e}"));
        #[cfg(unix)]
        if pre.is_some()
            && let Some(m) = c.mode
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&c.path, std::fs::Permissions::from_mode(m))
                .map_err(|e| format!("{shown}: restored, mode not set: {e}"))?;
        }
        recorded
    }
}

/// `list` (oldest first) with each group as one entry: its newest member,
/// counted undone only when every member is.
fn collapse(list: Vec<Checkpoint>) -> Vec<Checkpoint> {
    let mut out: Vec<Checkpoint> = Vec::new();
    for c in list {
        match c
            .group
            .and_then(|g| out.iter().position(|k| k.group == Some(g)))
        {
            Some(i) => {
                let undone = out[i].undone && c.undone;
                out[i] = Checkpoint { undone, ..c };
            }
            None => out.push(c),
        }
    }
    out
}

/// Repairs the tail of the open index `f` (at `path`) a crash left: a
/// complete line missing its newline gets it, a fragment is cut.
fn repair_tail(f: &mut std::fs::File, path: &Path) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    let mut last = [0u8; 1];
    f.seek(SeekFrom::End(-1))?;
    f.read_exact(&mut last)?;
    if last[0] == b'\n' {
        return Ok(());
    }
    // The last line's start: the byte after the last newline.
    let mut end = len;
    let mut start = 0;
    while end > 0 {
        let window = end.min(64 * 1024);
        let from = end - window;
        f.seek(SeekFrom::Start(from))?;
        let mut buf = Vec::with_capacity(window as usize);
        (&mut *f).take(window).read_to_end(&mut buf)?;
        if let Some(pos) = buf.iter().rposition(|&b| b == b'\n') {
            start = from + pos as u64 + 1;
            break;
        }
        end = from;
    }
    let tail_len = len - start;
    let complete = tail_len <= 1024 * 1024 && {
        let mut frag = Vec::with_capacity(tail_len as usize);
        f.seek(SeekFrom::Start(start))?;
        (&mut *f).take(tail_len).read_to_end(&mut frag)?;
        serde_json::from_slice::<Line>(&frag).is_ok()
    };
    if complete {
        f.write_all(b"\n")
    } else {
        let mut o = std::fs::OpenOptions::new();
        o.write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW);
        }
        o.open(path)?.set_len(start)
    }
}

/// The note after the first eviction: what `/undo` still reaches.
pub fn evict_note(cap: u64) -> String {
    format!(
        "oldest checkpoints dropped to stay within {} MiB · /undo reaches the most recent changes",
        cap / (1024 * 1024)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".govrun")).unwrap();
        d
    }

    #[test]
    fn keeps_and_restores_exact_bytes() {
        let d = ws();
        let f = d.path().canonicalize().unwrap().join("a.txt");
        std::fs::write(&f, b"old\r\nbytes\0").unwrap();
        let c = Checkpoints::new(d.path(), "s1");
        assert_eq!(
            c.keep(&f, "a.txt", Some(b"old\r\nbytes\0"), b"new"),
            Kept::At(1)
        );
        std::fs::write(&f, b"new").unwrap();
        let cp = c.pick(None).unwrap();
        assert!(!c.changed_since(&cp));
        c.restore(&cp, &Fence::new(d.path()).unwrap()).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"old\r\nbytes\0");
        assert!(c.list()[0].undone);
        // The undo kept what it replaced: `/undo u1` takes it back; a
        // plain undo has nothing left.
        assert!(c.pick(None).is_err());
        let back = c.pick_undo(1).unwrap();
        assert_eq!(back.undo_of, Some(1));
        assert!(!c.changed_since(&back));
    }

    #[cfg(unix)]
    #[test]
    fn pre_images_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = ws();
        let f = d.path().join("a.txt");
        let c = Checkpoints::new(d.path(), "s1");
        c.keep(&f, "a.txt", Some(b"x"), b"y");
        let kept = c.dir().join("1-a.txt");
        let mode = std::fs::metadata(kept).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_created_file_is_a_marker_and_undo_removes_it() {
        let d = ws();
        let f = d.path().canonicalize().unwrap().join("n.txt");
        let c = Checkpoints::new(d.path(), "s1");
        assert_eq!(c.keep(&f, "n.txt", None, b"hi"), Kept::At(1));
        assert!(c.dir().join("1-n.txt.new").exists());
        std::fs::write(&f, b"hi").unwrap();
        c.restore(&c.pick(None).unwrap(), &Fence::new(d.path()).unwrap())
            .unwrap();
        assert!(!f.exists());
    }

    #[test]
    fn the_cap_stops_keeping() {
        let d = ws();
        let f = d.path().join("a.txt");
        let c = Checkpoints::new(d.path(), "s1").with_cap(10);
        assert_eq!(c.keep(&f, "a.txt", Some(b"12345678"), b"x"), Kept::At(1));
        assert_eq!(c.keep(&f, "a.txt", Some(b"123"), b"y"), Kept::Cap);
        assert_eq!(c.list().len(), 1);
        let index = std::fs::metadata(c.dir().join("index.jsonl"))
            .unwrap()
            .len();
        assert_eq!(c.used(), 8 + index);
    }

    #[test]
    fn a_pre_image_that_changed_on_disk_is_not_restored() {
        let d = ws();
        let f = d.path().canonicalize().unwrap().join("a.txt");
        std::fs::write(&f, b"new").unwrap();
        let c = Checkpoints::new(d.path(), "s1");
        assert_eq!(c.keep(&f, "a.txt", Some(b"old bytes"), b"new"), Kept::At(1));
        let fence = Fence::new(d.path()).unwrap();
        // Same length, other bytes.
        std::fs::write(c.dir().join("1-a.txt"), b"OLD BYTES").unwrap();
        let why = c.restore(&c.pick(None).unwrap(), &fence).unwrap_err();
        assert!(why.contains("does not match"), "{why}");
        // Cut short.
        std::fs::write(c.dir().join("1-a.txt"), b"old").unwrap();
        let why = c.restore(&c.pick(None).unwrap(), &fence).unwrap_err();
        assert!(why.contains("does not match"), "{why}");
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
    }

    #[test]
    fn an_old_index_line_without_a_pre_image_hash_still_restores() {
        let d = ws();
        let f = d.path().canonicalize().unwrap().join("a.txt");
        std::fs::write(&f, b"new").unwrap();
        let c = Checkpoints::new(d.path(), "s1");
        c.keep(&f, "a.txt", Some(b"old"), b"new");
        let index = c.dir().join("index.jsonl");
        let text = std::fs::read_to_string(&index).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        v.as_object_mut().unwrap().remove("pre_sha256");
        std::fs::write(&index, format!("{v}\n")).unwrap();
        c.restore(&c.pick(None).unwrap(), &Fence::new(d.path()).unwrap())
            .unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"old");
    }

    #[test]
    fn a_torn_index_tail_is_cut_and_a_complete_one_kept() {
        let d = ws();
        let root = d.path().canonicalize().unwrap();
        let c = Checkpoints::new(d.path(), "s1");
        c.keep(&root.join("a"), "a", Some(b"a0"), b"a1");
        let index = c.dir().join("index.jsonl");
        // A complete line whose newline never landed.
        let text = std::fs::read_to_string(&index).unwrap();
        std::fs::write(&index, text.trim_end()).unwrap();
        c.keep(&root.join("b"), "b", Some(b"b0"), b"b1");
        // A fragment of a line, torn by a crash.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&index)
            .unwrap();
        f.write_all(b"{\"kind\":\"kept\",\"n\":3,\"at").unwrap();
        drop(f);
        c.keep(&root.join("c"), "c", Some(b"c0"), b"c1");
        let shown: Vec<String> = c.list().iter().map(|k| k.shown.clone()).collect();
        assert_eq!(shown, ["a", "b", "c"]);
        assert_eq!(c.skipped(), 0);
    }

    #[test]
    fn a_checkpoint_with_a_pending_undo_ask_is_not_evicted() {
        let d = ws();
        let root = d.path().canonicalize().unwrap();
        let pre = vec![b'x'; 3000];
        // Room for two pre-images and the index.
        let cap = 6000 + 2000;
        let c = std::sync::Arc::new(Checkpoints::new(d.path(), "s1").with_cap(cap));
        for name in ["a", "b"] {
            let _t = c.begin_turn();
            c.keep(&root.join(name), name, Some(&pre), b"y");
        }
        c.pin(1);
        let _t = c.begin_turn();
        c.keep(&root.join("z"), "z", Some(&pre), b"y");
        let kept: Vec<String> = c.list().iter().map(|k| k.shown.clone()).collect();
        assert_eq!(kept, ["a", "z"]);
        c.unpin(1);
    }

    #[test]
    fn nth_recent_and_changed_since() {
        let d = ws();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        let c = Checkpoints::new(d.path(), "s1");
        c.keep(&a, "a", Some(b"a0"), b"a1");
        c.keep(&b, "b", Some(b"b0"), b"b1");
        std::fs::write(&a, b"a1").unwrap();
        std::fs::write(&b, b"b1 and a person's edit").unwrap();
        assert_eq!(c.pick(Some(2)).unwrap().shown, "a");
        assert_eq!(c.pick(Some(1)).unwrap().shown, "b");
        assert!(c.pick(Some(3)).is_err());
        assert!(c.changed_since(&c.pick(Some(1)).unwrap()));
        assert!(!c.changed_since(&c.pick(Some(2)).unwrap()));
    }

    #[test]
    fn dropped_entries_are_not_listed() {
        let d = ws();
        let f = d.path().join("a");
        let c = Checkpoints::new(d.path(), "s1");
        c.keep(&f, "a", Some(b"x"), b"y");
        c.drop_entry(1);
        assert!(c.list().is_empty());
        assert_eq!(c.keep(&f, "a", Some(b"x"), b"y"), Kept::At(2));
    }

    #[test]
    fn orphans_are_pruned_with_their_session() {
        let d = ws();
        let f = d.path().join("a");
        std::fs::create_dir_all(d.path().join(".govrun/sessions")).unwrap();
        std::fs::write(d.path().join(".govrun/sessions/live.jsonl"), "").unwrap();
        Checkpoints::new(d.path(), "live").keep(&f, "a", Some(b"x"), b"y");
        // An orphan's holder has ended: its folder is written by hand, as
        // a `Checkpoints` here would hold the folder's lock for the life
        // of the process (and Windows keeps a held file from removal).
        let gone = checkpoints_dir(d.path(), "gone");
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::write(gone.join("1"), "y").unwrap();
        assert_eq!(
            prune_orphans(d.path(), std::time::Duration::from_secs(3600)),
            0
        );
        assert_eq!(prune_orphans(d.path(), std::time::Duration::ZERO), 1);
        assert!(!gone.exists());
        assert!(checkpoints_dir(d.path(), "live").exists());
    }

    /// A folder `keep` wrote is one `prune_orphans` recognises. Unix only:
    /// a `Checkpoints` holds its folder's lock for the life of the process,
    /// and Windows never removes a held file.
    #[cfg(unix)]
    #[test]
    fn a_kept_folder_is_pruned_once_its_session_is_gone() {
        let d = ws();
        let f = d.path().join("a");
        let gone = Checkpoints::new(d.path(), "gone");
        gone.keep(&f, "a", Some(b"x"), b"y");
        assert!(gone.dir().exists());
        assert_eq!(prune_orphans(d.path(), std::time::Duration::ZERO), 1);
        assert!(!gone.dir().exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_checkpoint_folder_is_refused() {
        let d = ws();
        let out = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(out.path(), d.path().join(".govrun/checkpoints")).unwrap();
        let c = Checkpoints::new(d.path(), "s1");
        let f = d.path().join("a");
        assert!(matches!(c.keep(&f, "a", Some(b"x"), b"y"), Kept::Failed(_)));
        assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
    }

    /// Appends `line` to the index as it stands on disk.
    fn forge(c: &Checkpoints, line: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(c.dir().join("index.jsonl"))
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    fn kept_line(n: u32, path: &str, file: &str, sha: &str) -> String {
        serde_json::json!({
            "kind": "kept", "n": n, "at": 1, "path": path, "shown": "x",
            "existed": true, "size": 1, "after_len": 1,
            "after_sha256": sha, "file": file
        })
        .to_string()
    }

    #[test]
    fn forged_index_lines_are_skipped_or_refused_and_nothing_is_written() {
        let d = ws();
        let root = d.path().canonicalize().unwrap();
        let fence = Fence::new(&root).unwrap();
        let f = root.join("a.txt");
        std::fs::write(&f, b"now").unwrap();
        let c = Checkpoints::new(&root, "s1");
        assert_eq!(c.keep(&f, "a.txt", Some(b"was"), b"now"), Kept::At(1));
        let good = "0".repeat(64);
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().canonicalize().unwrap().join("v.txt");
        std::fs::write(&victim, b"theirs").unwrap();
        std::fs::write(c.dir().join("2-v.txt"), b"evil").unwrap();
        // An outside path: listed, but refused before anything is read.
        forge(
            &c,
            &kept_line(2, victim.to_str().unwrap(), "2-v.txt", &good),
        );
        // An absolute file, a `..` file, a forged hash: skipped.
        forge(&c, &kept_line(3, f.to_str().unwrap(), "/etc/passwd", &good));
        forge(&c, &kept_line(4, f.to_str().unwrap(), "../../x", &good));
        forge(&c, &kept_line(5, f.to_str().unwrap(), "5-a.txt", "123"));
        forge(&c, "not json");
        assert_eq!(c.skipped(), 4);
        let list = c.list();
        assert_eq!(list.iter().map(|c| c.n).collect::<Vec<_>>(), vec![1, 2]);
        let forged = c.pick(Some(1)).unwrap();
        let why = c.restore(&forged, &fence).unwrap_err();
        assert!(
            why.contains("outside the folders the agent may change now"),
            "{why}"
        );
        assert_eq!(std::fs::read(&victim).unwrap(), b"theirs");
        assert!(!c.list()[1].undone);
        // The real one still restores, with its mode.
        c.restore(&c.pick(Some(2)).unwrap(), &fence).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"was");
    }

    #[test]
    fn a_forgotten_added_root_is_refused() {
        let d = ws();
        let root = d.path().canonicalize().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let extra = extra.path().canonicalize().unwrap();
        let fence = Fence::new(&root).unwrap();
        fence.add_write_root(extra.clone());
        let f = extra.join("e.txt");
        std::fs::write(&f, b"new").unwrap();
        let c = Checkpoints::new(&root, "s1");
        c.keep(&f, "e.txt", Some(b"old"), b"new");
        assert!(c.verify(&c.pick(None).unwrap(), &fence).is_ok());
        fence.forget_grants();
        assert!(c.restore(&c.pick(None).unwrap(), &fence).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn the_mode_comes_back_and_markers_count_toward_the_cap() {
        use std::os::unix::fs::PermissionsExt;
        let d = ws();
        let root = d.path().canonicalize().unwrap();
        let f = root.join("run.sh");
        std::fs::write(&f, b"a").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o750)).unwrap();
        let c = Checkpoints::new(&root, "s1");
        c.keep(&f, "run.sh", Some(b"a"), b"b");
        std::fs::write(&f, b"b").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        c.restore(&c.pick(None).unwrap(), &Fence::new(&root).unwrap())
            .unwrap();
        let mode = std::fs::metadata(&f).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o750);
        let small = Checkpoints::new(&root, "s2").with_cap(MARKER_BYTES - 1);
        assert_eq!(small.keep(&root.join("n"), "n", None, b"x"), Kept::Cap);
    }

    #[cfg(unix)]
    #[test]
    fn a_second_holder_cannot_take_the_lock() {
        let d = ws();
        let p = d.path().join("lock");
        let first = take_lock(&p).expect("first");
        assert!(take_lock(&p).is_none());
        drop(first);
        assert!(take_lock(&p).is_some());
    }

    #[test]
    fn the_checkpoints_folder_ignores_itself() {
        let d = ws();
        let c = Checkpoints::new(d.path(), "s1");
        assert!(c.claim());
        let ignore = d.path().join(".govrun/checkpoints/.gitignore");
        assert_eq!(std::fs::read_to_string(ignore).unwrap(), "*\n");
    }
}
