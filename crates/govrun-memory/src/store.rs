//! The journal store: append-only facts on disk, an advisory lock so two
//! processes never interleave a line, and a digest regenerated from the
//! live facts.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use govrun_agent::{Fact, FactKind};

const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_POLL: Duration = Duration::from_millis(20);
/// chars/3.5 heuristic; cap the digest at 2 000 tokens, i.e. 7 000 chars.
const DIGEST_CHAR_CAP: usize = 7_000;
const MIN_DIGEST_CONFIDENCE: f32 = 0.3;
#[cfg(unix)]
const PRIVATE_MODE: u32 = 0o600;
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
const AGENT_OPEN: &str = govrun_agent::untrusted::AGENT_FACTS_OPEN;
const UNTRUSTED: &str = govrun_agent::memory::UNTRUSTED_MARK;
const KIND_ORDER: [FactKind; 5] = [
    FactKind::Decision,
    FactKind::Location,
    FactKind::Gotcha,
    FactKind::Command,
    FactKind::Preference,
];

fn io_err<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

fn kind_word(kind: FactKind) -> &'static str {
    match kind {
        FactKind::Decision => "decision",
        FactKind::Location => "location",
        FactKind::Gotcha => "gotcha",
        FactKind::Command => "command",
        FactKind::Preference => "preference",
    }
}

/// First 16 hex characters of the SHA-256 of `kind` + `text`, so the same
/// fact recorded twice gets the same id.
fn fact_id(kind: FactKind, text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind_word(kind).as_bytes());
    hasher.update(b"\0");
    hasher.update(text.as_bytes());
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A relative path made only of ordinary (`Normal`) or `.` (`CurDir`)
/// components — the only shape a fact's `files` entries are trusted to
/// carry. Checking every component, rather than just looking for `..` and
/// calling `is_absolute()`, also rejects whatever `Path::components()`
/// treats as a prefix or a root on the platform the crate is compiled for:
/// a Windows drive prefix (`C:foo`) or a rooted path (`\foo`), on a build
/// targeting Windows, are unsafe there the same way an absolute unix path
/// or a `..` is unsafe everywhere.
fn is_safe_relative(f: &str) -> bool {
    Path::new(f)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Replaces newlines, carriage returns and every other control character
/// with a space, so a fact's text or a file name can never inject a second
/// digest line (or a fake heading) into `digest.md`.
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Who wrote a journal line: the main agent, a named subagent, or the
/// native harness pane running a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub agent: String,
    pub session: String,
}

/// One line of `journal.jsonl`, and what [`JournalStore::all`] and
/// [`JournalStore::stale`] return.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Journaled {
    pub id: String,
    pub kind: FactKind,
    pub text: String,
    #[serde(default)]
    pub files: Vec<String>,
    pub confidence: f32,
    pub source: SourceInfo,
    pub ts: String,
    #[serde(default)]
    pub supersedes: Option<String>,
    #[serde(default)]
    pub retracted: bool,
}

/// What [`JournalStore::append`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppendReport {
    pub added: u32,
    pub skipped: u32,
    pub refused: u32,
}

/// The shared memory journal for one repository, opened by one agent
/// identity (`agent`, `session`) that every appended fact is stamped with.
pub struct JournalStore {
    dir: PathBuf,
    agent: String,
    session: String,
}

impl JournalStore {
    /// Opens (creating if missing) `.govrun/memory/` under `workspace`.
    pub fn open(workspace: &Path, agent: &str, session: &str) -> io::Result<Self> {
        let dir = workspace.join(".govrun").join("memory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(PRIVATE_DIR_MODE)
                .create(&dir)?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(&dir)?;
        }
        let store = JournalStore {
            dir,
            agent: agent.to_string(),
            session: session.to_string(),
        };
        if !store.journal_path().exists() {
            let mut opts = OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            opts.mode(PRIVATE_MODE);
            opts.open(store.journal_path())?;
        }
        if !store.digest_path().exists() {
            // The lock is taken here (not implicitly assumed) so a second
            // process opening the same memory dir at the same instant never
            // races the first digest write.
            store.with_write_lock(|| store.regenerate_digest_locked())?;
        }
        Ok(store)
    }

    fn journal_path(&self) -> PathBuf {
        self.dir.join("journal.jsonl")
    }

    fn digest_path(&self) -> PathBuf {
        self.dir.join("digest.md")
    }

    fn lock_path(&self) -> PathBuf {
        self.dir.join(".lock")
    }

    fn lock_file(&self) -> io::Result<File> {
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        opts.mode(PRIVATE_MODE);
        opts.open(self.lock_path())
    }

    /// Runs `f` under the journal's exclusive lock. Never blocks the turn:
    /// gives up after [`LOCK_TIMEOUT`] and returns `WouldBlock`.
    fn with_write_lock<T>(&self, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let file = self.lock_file()?;
        let mut rw = fd_lock::RwLock::new(file);
        let start = Instant::now();
        loop {
            match rw.try_write() {
                Ok(_guard) => return f(),
                Err(_) if start.elapsed() < LOCK_TIMEOUT => thread::sleep(LOCK_POLL),
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "memory journal lock timed out",
                    ));
                }
            }
        }
    }

    /// Runs `f` under a shared lock (any number of readers, no writer).
    fn with_read_lock<T>(&self, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let file = self.lock_file()?;
        let rw = fd_lock::RwLock::new(file);
        let start = Instant::now();
        loop {
            match rw.try_read() {
                Ok(_guard) => return f(),
                Err(_) if start.elapsed() < LOCK_TIMEOUT => thread::sleep(LOCK_POLL),
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "memory journal lock timed out",
                    ));
                }
            }
        }
    }

    /// Every parseable line, in file order. The journal is read as raw
    /// bytes and split on `\n` rather than decoded as one UTF-8 string, so
    /// a line torn mid multi-byte character (a crash or a partial write)
    /// cannot break the read: `serde_json::from_slice` rejects that one
    /// line on its own and every other line is unaffected. Unreadable
    /// lines are logged once per call (a count, not one line per bad
    /// line), never fail the read.
    fn read_all_raw(&self) -> io::Result<Vec<Journaled>> {
        let bytes = match fs::read(self.journal_path()) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        let mut skipped = 0u32;
        for chunk in bytes.split(|&b| b == b'\n') {
            if chunk.is_empty() {
                continue;
            }
            match serde_json::from_slice::<Journaled>(chunk) {
                Ok(j) => out.push(j),
                Err(_) => skipped += 1,
            }
        }
        if skipped > 0 {
            eprintln!("govrun-memory: skipped {skipped} unreadable journal line(s)");
        }
        Ok(out)
    }

    /// `true` when the journal file does not exist, is empty, or its last
    /// byte is `\n`.
    fn journal_ends_clean(&self) -> io::Result<bool> {
        let len = match fs::metadata(self.journal_path()) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(e) => return Err(e),
        };
        if len == 0 {
            return Ok(true);
        }
        let mut f = File::open(self.journal_path())?;
        f.seek(SeekFrom::End(-1))?;
        let mut last = [0u8; 1];
        f.read_exact(&mut last)?;
        Ok(last[0] == b'\n')
    }

    /// Appends `recs` as one batch: a leading `\n` is written first if the
    /// file is non-empty and does not already end in one (self-healing a
    /// torn tail from an earlier crash), then every record is written in a
    /// single `write_all`, and the file is synced once for the whole
    /// batch, not once per line.
    fn append_lines(&self, recs: &[Journaled]) -> io::Result<()> {
        if recs.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::new();
        if !self.journal_ends_clean()? {
            buf.push(b'\n');
        }
        for rec in recs {
            let mut line = serde_json::to_vec(rec).map_err(io_err)?;
            line.push(b'\n');
            buf.extend_from_slice(&line);
        }
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        opts.mode(PRIVATE_MODE);
        let mut file = opts.open(self.journal_path())?;
        file.write_all(&buf)?;
        file.sync_data()
    }

    /// Appends new facts. A fact whose id (same kind + exact text) matches
    /// a currently *live* fact is skipped, not re-added; a fact matching an
    /// id that was retracted or superseded is stored again (it is being
    /// learned anew). A fact whose text or any file entry looks like it
    /// carries a secret, or whose `files` contains an absolute path or a
    /// `..` component, is refused rather than stored.
    pub fn append(&self, facts: &[Fact]) -> io::Result<AppendReport> {
        self.with_write_lock(|| {
            let mut report = AppendReport::default();
            if facts.is_empty() {
                return Ok(report);
            }
            let raw = self.read_all_raw()?;
            let mut live_ids: HashSet<String> =
                live_facts(&raw).into_iter().map(|j| j.id).collect();
            // The agent never brings back a fact someone forgot, in this
            // session or a later one: an id with a retraction line is
            // refused when the agent appends it.
            let forgotten: HashSet<&str> = if self.agent == govrun_agent::memory::AGENT_SOURCE {
                raw.iter()
                    .filter(|j| j.retracted)
                    .map(|j| j.id.as_str())
                    .collect()
            } else {
                HashSet::new()
            };
            let now = chrono::Utc::now().to_rfc3339();
            let mut batch = Vec::new();
            for f in facts {
                if secret_hit(&f.text) || f.files.iter().any(|file| secret_hit(file)) {
                    report.refused += 1;
                    continue;
                }
                if !f.files.iter().all(|file| is_safe_relative(file)) {
                    report.refused += 1;
                    continue;
                }
                let id = fact_id(f.kind, &f.text);
                if live_ids.contains(&id) {
                    report.skipped += 1;
                    continue;
                }
                if forgotten.contains(id.as_str()) {
                    report.refused += 1;
                    continue;
                }
                let rec = Journaled {
                    id: id.clone(),
                    kind: f.kind,
                    text: f.text.clone(),
                    files: f.files.clone(),
                    confidence: f.confidence,
                    source: SourceInfo {
                        agent: self.agent.clone(),
                        session: self.session.clone(),
                    },
                    ts: now.clone(),
                    supersedes: None,
                    retracted: false,
                };
                live_ids.insert(id);
                batch.push(rec);
                report.added += 1;
            }
            self.append_lines(&batch)?;
            self.regenerate_digest_locked()?;
            Ok(report)
        })
    }

    /// Appends a retraction line for `id` (the fact's current state, with
    /// `retracted` set). `false` when `id` is not a live fact.
    pub fn retract(&self, id: &str) -> io::Result<bool> {
        self.with_write_lock(|| {
            let raw = self.read_all_raw()?;
            let live = live_facts(&raw);
            let Some(rec) = live.iter().find(|j| j.id == id) else {
                return Ok(false);
            };
            let mut retracted = rec.clone();
            retracted.retracted = true;
            retracted.ts = chrono::Utc::now().to_rfc3339();
            self.append_lines(std::slice::from_ref(&retracted))?;
            self.regenerate_digest_locked()?;
            Ok(true)
        })
    }

    /// [`JournalStore::retract`], only when the live fact's newest line
    /// was written by `writer`: `false` otherwise (a fact with the same
    /// kind and text the harness or you saved stays).
    pub fn retract_by(&self, id: &str, writer: &str) -> io::Result<bool> {
        self.with_write_lock(|| {
            let raw = self.read_all_raw()?;
            let live = live_facts(&raw);
            let Some(rec) = live.iter().find(|j| j.id == id && j.source.agent == writer) else {
                return Ok(false);
            };
            let mut retracted = rec.clone();
            retracted.retracted = true;
            retracted.ts = chrono::Utc::now().to_rfc3339();
            self.append_lines(std::slice::from_ref(&retracted))?;
            self.regenerate_digest_locked()?;
            Ok(true)
        })
    }

    /// Appends `fact` as a new line superseding `old_id`, hiding the old
    /// fact from [`JournalStore::all`] and the digest for as long as this
    /// line stays the newest claim against it (see [`live_facts`]).
    /// `old_id` must name a currently *live* fact and must differ from the
    /// new fact's own id; both are rejected with an error rather than
    /// silently accepted. That check stops a caller from directly naming
    /// an already-hidden id as `old_id` again, but since a fact's id is
    /// derived from its kind and text, not chosen by the caller, a new
    /// fact here can still land on the same id as one an earlier supersede
    /// line already hid (superseding B with A's original text, after A was
    /// superseded by B, closes such a loop). `live_facts` does not hide
    /// both sides of that loop: the more recent line's claim wins.
    pub fn supersede(&self, old_id: &str, fact: Fact) -> io::Result<String> {
        self.with_write_lock(|| {
            if secret_hit(&fact.text) || fact.files.iter().any(|file| secret_hit(file)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "fact text or files look like they contain a secret",
                ));
            }
            if !fact.files.iter().all(|file| is_safe_relative(file)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "fact files must be relative paths without `..`",
                ));
            }
            let raw = self.read_all_raw()?;
            let live = live_facts(&raw);
            if !live.iter().any(|j| j.id == old_id) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("supersede: {old_id} is not a live fact"),
                ));
            }
            let id = fact_id(fact.kind, &fact.text);
            if id == old_id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a fact cannot supersede itself",
                ));
            }
            let rec = Journaled {
                id: id.clone(),
                kind: fact.kind,
                text: fact.text,
                files: fact.files,
                confidence: fact.confidence,
                source: SourceInfo {
                    agent: self.agent.clone(),
                    session: self.session.clone(),
                },
                ts: chrono::Utc::now().to_rfc3339(),
                supersedes: Some(old_id.to_string()),
                retracted: false,
            };
            self.append_lines(std::slice::from_ref(&rec))?;
            self.regenerate_digest_locked()?;
            Ok(id)
        })
    }

    /// Live facts (not retracted, not superseded), oldest first.
    pub fn all(&self) -> io::Result<Vec<Journaled>> {
        self.with_read_lock(|| Ok(live_facts(&self.read_all_raw()?)))
    }

    /// The digest text. Takes the shared lock first and compares what the
    /// current journal would render to what is already on disk; only when
    /// they differ does it upgrade to the exclusive lock to recompute (the
    /// journal may have moved again) and write.
    pub fn digest(&self) -> io::Result<String> {
        let text = self.with_read_lock(|| {
            let raw = self.read_all_raw()?;
            let live = live_facts(&raw);
            Ok(render_digest(&raw, &live))
        })?;
        let current = fs::read_to_string(self.digest_path()).unwrap_or_default();
        if current == text {
            return Ok(text);
        }
        self.with_write_lock(|| self.regenerate_digest_locked())
    }

    /// Builds the digest from the current journal and writes it to
    /// `digest.md` (via a temp file and a rename, so a reader never sees a
    /// half-written file) only when it differs from what is already there.
    /// Called under the write lock the caller already holds.
    fn regenerate_digest_locked(&self) -> io::Result<String> {
        let raw = self.read_all_raw()?;
        let live = live_facts(&raw);
        let text = render_digest(&raw, &live);
        let current = fs::read_to_string(self.digest_path()).unwrap_or_default();
        if current != text {
            self.write_digest_atomic(&text)?;
        }
        Ok(text)
    }

    fn write_digest_atomic(&self, text: &str) -> io::Result<()> {
        let tmp_path = self.dir.join("digest.md.tmp");
        {
            let mut opts = OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            opts.mode(PRIVATE_MODE);
            let mut f = opts.open(&tmp_path)?;
            f.write_all(text.as_bytes())?;
            f.sync_data()?;
        }
        // `fs::rename` onto an existing file is atomic on unix but fails
        // on Windows; best-effort clear the destination first there.
        #[cfg(windows)]
        {
            let _ = fs::remove_file(self.digest_path());
        }
        fs::rename(&tmp_path, self.digest_path())
    }

    /// Live facts naming at least one file that no longer exists under
    /// `workspace`. A `files` entry that is absolute or contains `..` is
    /// never followed (it cannot be used to probe outside the workspace);
    /// a fact whose only file entries are unsafe is treated as
    /// unverifiable, not stale.
    pub fn stale(&self, workspace: &Path) -> io::Result<Vec<Journaled>> {
        let live = self.all()?;
        Ok(live
            .into_iter()
            .filter(|j| {
                let checkable: Vec<&String> =
                    j.files.iter().filter(|f| is_safe_relative(f)).collect();
                !checkable.is_empty() && checkable.iter().any(|f| !workspace.join(f).exists())
            })
            .collect())
    }
}

impl govrun_agent::MemoryStore for JournalStore {
    /// Resolves to the inherent `JournalStore::digest` (`io::Result<String>`
    /// takes priority over the trait method of the same name). Any error
    /// (a lock timeout, an I/O failure) is logged to stderr and collapsed
    /// to an empty digest rather than panicking.
    fn digest(&self) -> String {
        match self.digest() {
            Ok(text) => text,
            Err(e) => {
                eprintln!("govrun-memory: digest unavailable: {e}");
                String::new()
            }
        }
    }

    /// `self.append` resolves to the inherent method; its error (if any)
    /// propagates rather than being swallowed.
    fn record(&self, facts: &[Fact]) -> io::Result<()> {
        self.append(facts).map(|_| ())
    }
}

impl govrun_agent::memory::FactJournal for JournalStore {
    fn id_for(&self, fact: &Fact) -> String {
        fact_id(fact.kind, &fact.text)
    }

    /// One fact through [`JournalStore::append`]; the digest's fact lines
    /// counted after it.
    fn append_fact(&self, fact: &Fact) -> io::Result<govrun_agent::memory::FactAppend> {
        use govrun_agent::memory::FactAppend;
        let id = fact_id(fact.kind, &fact.text);
        let forgotten = self.with_read_lock(|| {
            Ok(self
                .read_all_raw()?
                .iter()
                .any(|j| j.id == id && j.retracted))
        })?;
        if forgotten {
            return Ok(FactAppend::Forgotten);
        }
        let report = self.append(std::slice::from_ref(fact))?;
        Ok(if report.added == 1 {
            let digest = self.digest()?;
            FactAppend::Added {
                id,
                digest_lines: digest.lines().filter(|l| l.starts_with("- ")).count(),
            }
        } else if report.skipped == 1 {
            FactAppend::Known { id }
        } else {
            FactAppend::Refused
        })
    }

    /// Only a fact the agent saved: one with the same id the harness or
    /// you saved is never retracted here.
    fn retract_fact(&self, id: &str) -> io::Result<bool> {
        self.retract_by(id, govrun_agent::memory::AGENT_SOURCE)
    }
}

/// The last line per id wins. A winning, non-retracted line's `supersedes`
/// hides its target only while that claim is newer (later in the journal)
/// than the target's own winning line: only *currently asserted* claims
/// count, built from winning lines alone, not from every historical
/// mention. This lets a fact re-learned after being superseded show up
/// again (its fresh winning line outruns the old claim against it), and it
/// resolves a supersede cycle (a new fact's content-derived id happening to
/// match an id an earlier supersede line already hid) to exactly one
/// visible side, the more recently asserted one, never both hidden and
/// never both visible. A retracted winning line is always hidden
/// regardless. Order is file order of each id's winning line, i.e. oldest
/// first, newest last.
fn live_facts(raw: &[Journaled]) -> Vec<Journaled> {
    let mut last_idx: HashMap<&str, usize> = HashMap::new();
    for (i, j) in raw.iter().enumerate() {
        last_idx.insert(j.id.as_str(), i);
    }
    let mut hidden: HashSet<&str> = HashSet::new();
    for &idx in last_idx.values() {
        let rec = &raw[idx];
        if rec.retracted {
            continue;
        }
        let Some(target) = rec.supersedes.as_deref() else {
            continue;
        };
        // Only a claim newer than the target's own most recent line still
        // applies; an older claim against a since-reasserted id is stale.
        if let Some(&target_idx) = last_idx.get(target) {
            if idx > target_idx {
                hidden.insert(target);
            }
        }
    }
    let mut winners: Vec<usize> = last_idx.into_values().collect();
    winners.sort_unstable();
    winners
        .into_iter()
        .filter_map(|idx| {
            let rec = &raw[idx];
            if rec.retracted || hidden.contains(rec.id.as_str()) {
                None
            } else {
                Some(rec.clone())
            }
        })
        .collect()
}

fn secret_hit(text: &str) -> bool {
    govrun_tools::secrets::redact(text).1 > 0
}

/// A fact the agent saved itself (`remember`).
fn by_agent(j: &Journaled) -> bool {
    j.source.agent == govrun_agent::memory::AGENT_SOURCE
}

fn digest_line(j: &Journaled) -> String {
    let files: Vec<String> = j.files.iter().map(|f| sanitize(f)).collect();
    // A fact the agent saved is marked and stripped of every fence
    // marker, so it cannot close the untrusted section it is fenced in.
    let (mark, text) = if by_agent(j) {
        (
            "(agent) ",
            govrun_agent::untrusted::defenced(sanitize(&j.text)),
        )
    } else {
        ("", sanitize(&j.text))
    };
    format!(
        "- {mark}{} ({} · {:.1} · {})",
        text,
        files.join(", "),
        j.confidence,
        sanitize(&j.source.agent)
    )
}

/// Builds the whole digest text for `raw`'s live facts in one pass: each
/// eligible line's length is computed once, then the newest-first walk
/// keeps lines until the char budget (the chars/3.5 <= 2 000 token
/// heuristic, minus the fixed header/footer overhead) runs out, and the
/// result is rendered exactly once (never rebuilt in a loop).
fn render_digest(raw: &[Journaled], live: &[Journaled]) -> String {
    let header = "# Memory digest (generated from journal.jsonl; do not edit)";
    let retracted = raw.iter().filter(|j| j.retracted).count();
    let generated = raw
        .last()
        .map(|j| j.ts.clone())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string());
    let footer = format!(
        "{} facts, {retracted} retracted, generated {generated}",
        raw.len()
    );

    let eligible: Vec<&Journaled> = live
        .iter()
        .filter(|j| j.confidence >= MIN_DIGEST_CONFIDENCE)
        .collect();
    let lines: Vec<String> = eligible.iter().map(|j| digest_line(j)).collect();
    let lens: Vec<usize> = lines.iter().map(|l| l.chars().count() + 1).collect();

    // Fixed overhead of "{header}\n\n{body}\n{footer}\n" once body is
    // non-empty: 2 chars for the blank line after the header, 1 for the
    // blank line before the footer, 1 for the footer's trailing newline.
    // The agent's section adds its fence, the untrusted mark and their
    // newlines.
    let fence = if eligible.iter().any(|j| by_agent(j)) {
        AGENT_OPEN.chars().count()
            + govrun_agent::untrusted::AGENT_FACTS_CLOSE.chars().count()
            + UNTRUSTED.chars().count()
            + 4
    } else {
        0
    };
    let fixed = header.chars().count() + footer.chars().count() + fence;
    let body_budget = DIGEST_CHAR_CAP.saturating_sub(fixed + 4);

    let mut total = 0usize;
    let mut keep_from = eligible.len();
    for i in (0..eligible.len()).rev() {
        let l = lens[i];
        if total + l > body_budget {
            break;
        }
        total += l;
        keep_from = i;
    }

    let kept_facts = &eligible[keep_from..];
    let kept_lines = &lines[keep_from..];
    // The user's and the harness's facts first; the agent's in a fenced
    // section of their own, marked as data.
    let section = |agent: bool| {
        let mut out = String::new();
        for kind in KIND_ORDER {
            for (j, line) in kept_facts.iter().zip(kept_lines.iter()) {
                if j.kind == kind && by_agent(j) == agent {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        out
    };
    let mut body = section(false);
    let agent = section(true);
    if !agent.is_empty() {
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&format!(
            "{AGENT_OPEN}\n{UNTRUSTED}\n{agent}{}\n",
            govrun_agent::untrusted::AGENT_FACTS_CLOSE
        ));
    }

    if body.is_empty() {
        format!("{header}\n\n{footer}\n")
    } else {
        format!("{header}\n\n{body}\n{footer}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_kind_and_text_share_an_id() {
        assert_eq!(
            fact_id(FactKind::Decision, "use a map"),
            fact_id(FactKind::Decision, "use a map")
        );
        assert_ne!(
            fact_id(FactKind::Decision, "use a map"),
            fact_id(FactKind::Gotcha, "use a map")
        );
        assert_eq!(fact_id(FactKind::Decision, "use a map").len(), 16);
    }

    #[test]
    fn live_facts_hides_retracted_and_superseded() {
        let src = SourceInfo {
            agent: "main".into(),
            session: "s1".into(),
        };
        let mk = |id: &str, supersedes: Option<&str>, retracted: bool| Journaled {
            id: id.to_string(),
            kind: FactKind::Decision,
            text: "x".into(),
            files: vec![],
            confidence: 0.9,
            source: src.clone(),
            ts: "t0".into(),
            supersedes: supersedes.map(str::to_string),
            retracted,
        };
        // "a" then its own retraction line (same id, later in the file).
        let a = mk("a", None, false);
        let a_retracted = mk("a", None, true);
        // "c" then "d" superseding it.
        let c = mk("c", None, false);
        let d = mk("d", Some("c"), false);
        // untouched fact stays live.
        let e = mk("e", None, false);

        let raw = vec![a, a_retracted, c, d, e];
        let live = live_facts(&raw);
        let ids: Vec<&str> = live.iter().map(|j| j.id.as_str()).collect();
        assert!(!ids.contains(&"a"));
        assert!(!ids.contains(&"c"));
        assert!(ids.contains(&"d"));
        assert!(ids.contains(&"e"));
        // oldest-first, newest-last: "d" (index 3) precedes "e" (index 4).
        assert_eq!(ids, ["d", "e"]);
    }

    #[test]
    fn is_safe_relative_rejects_absolute_and_parent_dir() {
        assert!(is_safe_relative("src/a.rs"));
        assert!(is_safe_relative("./src/a.rs"));
        assert!(!is_safe_relative("/etc/passwd"));
        assert!(!is_safe_relative("../secrets.env"));
        assert!(!is_safe_relative("a/../../b"));
    }

    #[cfg(unix)]
    #[test]
    fn is_safe_relative_on_unix_allows_windowsish_looking_names() {
        // No drive-prefix or backslash-separator concept on unix: these are
        // just ordinary filenames, safely joinable under the workspace.
        assert!(is_safe_relative("C:foo"));
        assert!(is_safe_relative("\\foo"));
    }

    #[cfg(windows)]
    #[test]
    fn is_safe_relative_on_windows_rejects_drive_prefix_and_root() {
        assert!(!is_safe_relative("C:foo"));
        assert!(!is_safe_relative("C:\\foo"));
        assert!(!is_safe_relative("\\foo"));
        assert!(!is_safe_relative("..\\secrets.env"));
        assert!(is_safe_relative("src\\a.rs"));
        assert!(is_safe_relative(".\\src\\a.rs"));
    }

    #[test]
    fn sanitize_neutralizes_control_characters() {
        assert_eq!(sanitize("a\nb\rc\td"), "a b c d");
        assert_eq!(sanitize("plain text"), "plain text");
    }
}
