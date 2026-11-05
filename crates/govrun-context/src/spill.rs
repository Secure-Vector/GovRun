//! Spill storage: full tool output kept outside the context, addressable by
//! handle so the model can re-read any part of it.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where a spilled output lives and how big it is.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpillHandle {
    pub key: String,
    pub bytes: u64,
}

/// Stores and retrieves spilled content.
pub trait SpillStore {
    fn put(&self, call_id: &str, content: &str) -> SpillHandle;
    /// The whole content, or the byte `range` of it (clamped to the content;
    /// a range that splits a character is widened lossily).
    fn get(&self, h: &SpillHandle, range: Option<Range<usize>>) -> Option<String>;

    /// Ties what is spilled from now on to the session `id`, so it goes
    /// when that session's log goes. A later binding (a new session after
    /// `/clear`) moves it; what was spilled before stays readable.
    fn bind_session(&self, _id: &str) {}

    /// [`SpillStore::bind_session`] for a subagent that shares its
    /// parent's store: binds only when nothing is bound yet.
    fn adopt_session(&self, _id: &str) {}

    /// The session folder new spills go to (its name under the spill
    /// root), or `None` when they go to the root itself.
    fn folder(&self) -> Option<String> {
        None
    }
}

/// The workspace-relative path the model reads a spilled `key` at:
/// `.govrun/spill/<folder>/<key>.txt`, or `.govrun/spill/<key>.txt` when
/// no session folder is bound. The only place this path is built.
pub fn spill_path(folder: Option<&str>, key: &str) -> String {
    match folder {
        Some(f) => format!("{}/{f}/{key}.txt", crate::SPILL_DIR),
        None => format!("{}/{key}.txt", crate::SPILL_DIR),
    }
}

/// Where the spill file of `key` is under the spill `root`: `current`
/// (the bound session's folder) first, then the root (older spills),
/// then any other session's folder. Only regular files count; a `key`
/// that is not one this store makes finds nothing.
pub fn find_spill(root: &Path, current: Option<&Path>, key: &str) -> Option<PathBuf> {
    if !valid_key(key) {
        return None;
    }
    let name = format!("{key}.txt");
    let is_file = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    if let Some(own) = current.map(|d| d.join(&name)).filter(|p| is_file(p)) {
        return Some(own);
    }
    let flat = root.join(&name);
    if is_file(&flat) {
        return Some(flat);
    }
    std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path().join(&name))
        .find(|p| is_file(p))
}

/// First 16 hex characters of the SHA-256 of the content.
pub fn spill_key(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn slice(content: &str, range: Option<Range<usize>>) -> String {
    match range {
        None => content.to_string(),
        Some(r) => {
            let end = r.end.min(content.len());
            let start = r.start.min(end);
            String::from_utf8_lossy(&content.as_bytes()[start..end]).into_owned()
        }
    }
}

/// Spill files in a directory: `<root>/<session>/<key>.txt` once a
/// session is bound ([`SpillStore::bind_session`]), `<root>/<key>.txt`
/// before. Identical content shares a file. The folders are owner-only
/// (0700) and the files too (0600): spilled output can hold what a tool
/// read. A session's folder is removed with its log ([`prune_orphans`]).
/// A failed write leaves the handle unreadable (`get` returns None)
/// rather than failing the turn; the entry still shows the head and tail.
#[derive(Debug, Clone)]
pub struct DirSpill {
    root: PathBuf,
    /// Where puts go: the root, or the bound session's folder.
    dir: std::sync::Arc<Mutex<Option<PathBuf>>>,
}

/// Makes `dir` (and missing parents) and sets it owner-only.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let m = std::fs::symlink_metadata(dir)?;
    if m.file_type().is_symlink() || !m.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} is a link or not a folder",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Through the opened folder (checked above not to be a link), not
        // by path.
        let f = std::fs::File::open(dir)?;
        if !f.metadata()?.is_dir() {
            return Err(std::io::Error::other(format!(
                "{} is not a folder",
                dir.display()
            )));
        }
        f.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A session id as a folder name: letters, digits, `-` and `_` only.
fn session_dir_name(id: &str) -> Option<String> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then(|| id.to_string())
}

impl DirSpill {
    pub fn new(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let root = dir.into();
        private_dir(&root)?;
        Ok(Self {
            root,
            dir: std::sync::Arc::default(),
        })
    }

    /// The folder new spills go to.
    pub fn dir(&self) -> PathBuf {
        self.dir
            .lock()
            .ok()
            .and_then(|d| d.clone())
            .unwrap_or_else(|| self.root.clone())
    }

    pub fn path_for(&self, key: &str) -> PathBuf {
        self.dir().join(format!("{key}.txt"))
    }

    /// Where `key` is: this session's folder, the root (older spills), or
    /// another session's folder (a resumed session's earlier runs). Only
    /// regular files are read.
    fn find(&self, key: &str) -> Option<PathBuf> {
        find_spill(&self.root, Some(&self.dir()), key)
    }
}

impl DirSpill {
    /// Points new spills at `<root>/<id>`; `replace` false leaves a folder
    /// already bound as it is.
    fn bind(&self, id: &str, replace: bool) {
        let Some(name) = session_dir_name(id) else {
            return;
        };
        let Ok(mut dir) = self.dir.lock() else {
            return;
        };
        if dir.is_some() && !replace {
            return;
        }
        let folder = self.root.join(name);
        if private_dir(&folder).is_ok() {
            *dir = Some(folder);
        }
    }
}

fn valid_key(key: &str) -> bool {
    key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

impl SpillStore for DirSpill {
    fn put(&self, _call_id: &str, content: &str) -> SpillHandle {
        let key = spill_key(content);
        let dir = self.dir();
        let path = dir.join(format!("{key}.txt"));
        if !path.exists() {
            // Unique per process and per write, so two writers (another
            // native-harness process on the same repo, or two threads) never share a tmp file;
            // the rename is atomic and identical content makes either winner fine.
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!("{key}.{}.{n}.tmp", std::process::id()));
            // Created new and owner-only: a planted file or link at the
            // name fails the write instead of being followed.
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            let written = o
                .open(&tmp)
                .and_then(|mut f| std::io::Write::write_all(&mut f, content.as_bytes()))
                .is_ok();
            // A failed write can leave a partial tmp file; a failed rename
            // leaves a whole one. Neither may linger.
            if !written || std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        SpillHandle {
            key,
            bytes: content.len() as u64,
        }
    }

    fn get(&self, h: &SpillHandle, range: Option<Range<usize>>) -> Option<String> {
        // Keys are generated here; anything else never reaches the filesystem.
        if !valid_key(&h.key) {
            return None;
        }
        let content = std::fs::read_to_string(self.find(&h.key)?).ok()?;
        Some(slice(&content, range))
    }

    fn bind_session(&self, id: &str) {
        self.bind(id, true);
    }

    fn adopt_session(&self, id: &str) {
        self.bind(id, false);
    }

    fn folder(&self) -> Option<String> {
        let dir = self.dir.lock().ok()?.clone()?;
        Some(dir.file_name()?.to_string_lossy().into_owned())
    }
}

/// Removes the spill folders of `workspace` whose session log is gone
/// (`.govrun/sessions/<id>.jsonl`) and that nothing changed for
/// `min_age` (a session running elsewhere keeps its own); the number
/// removed. A link is never followed.
pub fn prune_orphans(workspace: &Path, min_age: std::time::Duration) -> usize {
    let root = workspace.join(".govrun").join("spill");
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

/// In-memory spill store for tests.
#[derive(Debug, Default)]
pub struct MemSpill {
    map: Mutex<HashMap<String, String>>,
}

impl MemSpill {
    pub fn len(&self) -> usize {
        self.map.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl SpillStore for MemSpill {
    fn put(&self, _call_id: &str, content: &str) -> SpillHandle {
        let key = spill_key(content);
        if let Ok(mut m) = self.map.lock() {
            m.entry(key.clone()).or_insert_with(|| content.to_string());
        }
        SpillHandle {
            key,
            bytes: content.len() as u64,
        }
    }

    fn get(&self, h: &SpillHandle, range: Option<Range<usize>>) -> Option<String> {
        let m = self.map.lock().ok()?;
        m.get(&h.key).map(|c| slice(c, range))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_spill_round_trip_and_ranges() {
        let tmp = tempfile::tempdir().unwrap();
        let s = DirSpill::new(tmp.path().join("spill")).unwrap();
        let h = s.put("c1", "hello world");
        assert_eq!(h.key.len(), 16);
        assert_eq!(h.bytes, 11);
        assert!(s.path_for(&h.key).exists());
        assert_eq!(s.get(&h, None).unwrap(), "hello world");
        assert_eq!(s.get(&h, Some(6..11)).unwrap(), "world");
        assert_eq!(s.get(&h, Some(6..999)).unwrap(), "world");
        assert_eq!(s.put("c2", "hello world"), h);
    }

    #[test]
    fn dir_spill_concurrent_writers_leave_no_tmp_files() {
        let tmp = tempfile::tempdir().unwrap();
        let s = std::sync::Arc::new(DirSpill::new(tmp.path()).unwrap());
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let s = s.clone();
                std::thread::spawn(move || s.put(&format!("c{i}"), "same content"))
            })
            .collect();
        let handles: Vec<SpillHandle> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(handles.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(s.get(&handles[0], None).unwrap(), "same content");
        let names: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![format!("{}.txt", handles[0].key)]);
    }

    #[test]
    fn dir_spill_rejects_foreign_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let s = DirSpill::new(tmp.path()).unwrap();
        let h = SpillHandle {
            key: "../../etc/passwd".into(),
            bytes: 1,
        };
        assert!(s.get(&h, None).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn spill_folders_and_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("spill");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let s = DirSpill::new(&root).unwrap();
        let h = s.put("c1", "flat");
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&s.path_for(&h.key)), 0o600);
        let s = DirSpill::new(&root).unwrap();
        s.bind_session("s1");
        let h = s.put("c1", "bound");
        assert_eq!(
            s.path_for(&h.key),
            root.join("s1").join(format!("{}.txt", h.key))
        );
        assert_eq!(mode(&root.join("s1")), 0o700);
        assert_eq!(mode(&s.path_for(&h.key)), 0o600);
    }

    #[test]
    fn a_later_run_reads_the_spill_of_an_earlier_one() {
        let tmp = tempfile::tempdir().unwrap();
        let first = DirSpill::new(tmp.path()).unwrap();
        first.bind_session("s1");
        let h = first.put("c1", "kept for a resume");
        let later = DirSpill::new(tmp.path()).unwrap();
        later.bind_session("s2");
        assert_eq!(later.get(&h, None).unwrap(), "kept for a resume");
        // A subagent adopts the folder already bound, never moves it.
        later.adopt_session("child");
        let h2 = later.put("c2", "mine");
        assert!(
            tmp.path()
                .join("s2")
                .join(format!("{}.txt", h2.key))
                .exists()
        );
        // A new session (`/clear`) moves it; the old folder stays readable.
        later.bind_session("s3");
        let h3 = later.put("c3", "after clear");
        assert!(
            tmp.path()
                .join("s3")
                .join(format!("{}.txt", h3.key))
                .exists()
        );
        assert_eq!(later.get(&h2, None).unwrap(), "mine");
    }

    #[test]
    fn spill_folders_go_with_their_session() {
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().join(".govrun").join("spill");
        let sessions = ws.path().join(".govrun").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(sessions.join("live.jsonl"), "").unwrap();
        for id in ["live", "gone"] {
            let s = DirSpill::new(&root).unwrap();
            s.bind_session(id);
            s.put("c", id);
        }
        // Young folders stay; old enough, the orphan goes.
        assert_eq!(
            prune_orphans(ws.path(), std::time::Duration::from_secs(3600)),
            0
        );
        assert_eq!(prune_orphans(ws.path(), std::time::Duration::ZERO), 1);
        assert!(root.join("live").exists());
        assert!(!root.join("gone").exists());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), root.join("linked")).unwrap();
            assert_eq!(prune_orphans(ws.path(), std::time::Duration::ZERO), 0);
            assert!(outside.path().exists());
        }
    }

    #[test]
    fn mem_spill_round_trip() {
        let s = MemSpill::default();
        let h = s.put("c", "abcdef");
        assert_eq!(s.get(&h, Some(1..3)).unwrap(), "bc");
        assert_eq!(s.len(), 1);
    }
}
