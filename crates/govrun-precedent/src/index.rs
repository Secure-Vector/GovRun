//! `.govrun/precedents.jsonl`: one entry per finished task, newest last.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::entry::Entry;

/// The index, relative to the workspace.
pub const INDEX_PATH: &str = ".govrun/precedents.jsonl";
/// The lock file appends hold.
pub const LOCK_PATH: &str = ".govrun/precedents.lock";
/// How long [`Index::append`] waits for another writer's lock.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Entries kept; the oldest go first.
pub const INDEX_MAX_ENTRIES: usize = 500;

/// Reads and appends the index.
#[derive(Debug, Default, Clone, Copy)]
pub struct Index;

impl Index {
    /// Every entry that parses, oldest first; an empty list when there is
    /// no index. A torn or foreign line is skipped.
    pub fn load(workspace: &Path) -> io::Result<Vec<Entry>> {
        let f = match File::open(workspace.join(INDEX_PATH)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(BufReader::new(f)
            .split(b'\n')
            .map_while(Result::ok)
            .filter_map(|raw| serde_json::from_slice::<Entry>(&raw).ok())
            .collect())
    }

    /// Adds `entry`, keeping the newest [`INDEX_MAX_ENTRIES`]. The file is
    /// rewritten through a fresh temp file and a rename, so a reader never
    /// sees half a line; it is created 0600, only under `.govrun/`, and
    /// never through a symlink, under an exclusive lock on
    /// [`LOCK_PATH`]. An unwritable folder is an error.
    pub fn append(workspace: &Path, entry: &Entry) -> io::Result<()> {
        Self::append_within(workspace, entry, LOCK_WAIT)
    }

    /// [`Index::append`] giving up after `wait` for the lock.
    pub fn append_within(workspace: &Path, entry: &Entry, wait: Duration) -> io::Result<()> {
        let path = govrun_learn::guard_path(workspace, INDEX_PATH)?;
        // One writer at a time across processes: load, add, rewrite.
        let lock_path = govrun_learn::guard_path(workspace, LOCK_PATH)?;
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut lock = fd_lock::RwLock::new(opts.open(&lock_path)?);
        // Never wait long on another writer: a session's exit must not
        // hang on the index.
        let deadline = Instant::now() + wait;
        // Poll with a short backoff: 10 ms doubling to 100 ms.
        let mut pause = Duration::from_millis(10);
        loop {
            match lock.try_write() {
                Ok(_held) => return Self::rewrite(workspace, &path, entry),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(100));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "the index is busy (another writer holds it)",
                    ));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Load, add, rewrite: under the lock [`Index::append`] holds.
    fn rewrite(workspace: &Path, path: &Path, entry: &Entry) -> io::Result<()> {
        let mut all = Self::load(workspace)?;
        all.push(entry.clone());
        if all.len() > INDEX_MAX_ENTRIES {
            let drop = all.len() - INDEX_MAX_ENTRIES;
            all.drain(..drop);
        }
        let mut text = String::new();
        for e in &all {
            text.push_str(&serde_json::to_string(e).map_err(io::Error::other)?);
            text.push('\n');
        }
        govrun_learn::write_atomic(path, &text)
    }
}
