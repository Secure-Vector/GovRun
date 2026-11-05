//! The built-in tools and helpers they share.

pub mod ask_user;
pub mod bash;
pub mod edit;
pub mod fetch;
pub mod glob;
pub mod grep;
pub mod job;
pub mod lsp;
pub mod lsp_client;
pub mod patch;
pub mod read;
pub mod search;
pub mod test;
pub mod test_parse;
pub mod todo;
#[cfg(windows)]
pub mod winjob;
pub mod write;

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Bytes examined for a NUL when deciding a file is binary.
pub(crate) const BINARY_PROBE: usize = 8 * 1024;

pub(crate) fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_PROBE)].contains(&0)
}

/// Largest index `<= i` on a char boundary.
pub(crate) fn floor_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Smallest index `>= i` on a char boundary.
pub(crate) fn ceil_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// An unpredictable temp name next to `path`: pid, a counter and the clock.
fn tmp_name(path: &Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let salt = (nanos as u64) ^ (n.rotate_left(32)) ^ ((std::process::id() as u64) << 16);
    path.with_file_name(format!(
        ".{name}.{}.{n}.{salt:016x}.tmp",
        std::process::id()
    ))
}

/// Writes `content` to `path` through a temporary file in the same folder and
/// a rename, keeping the previous file's permissions when it existed.
pub(crate) fn atomic_write(path: &Path, content: &[u8]) -> io::Result<()> {
    write_via(path, content, &tmp_name(path))
}

/// The temp file is created exclusively (a planted file or symlink at that
/// name makes the write fail rather than follow it) and, on Unix, with the
/// final mode from the start.
pub(crate) fn write_via(path: &Path, content: &[u8], tmp: &Path) -> io::Result<()> {
    use std::io::Write;
    if path.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no parent folder",
        ));
    }
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(perms.as_ref().map(|p| p.mode() & 0o7777).unwrap_or(0o666));
    }
    let mut file = opts.open(tmp)?;
    let result = (|| {
        file.write_all(content)?;
        file.sync_all()?;
        drop(file);
        if let Some(p) = perms {
            std::fs::set_permissions(tmp, p)?;
        }
        std::fs::rename(tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn planted_symlink_at_temp_name_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, "keep").unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        let target = ws.join("f.txt");
        let tmp = ws.join(".f.txt.tmp");
        std::os::unix::fs::symlink(&outside, &tmp).unwrap();
        assert!(write_via(&target, b"new", &tmp).is_err());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert!(!target.exists());
        // The planted link is left alone, not removed through.
        assert!(std::fs::symlink_metadata(&tmp).is_ok());
    }

    #[test]
    fn temp_names_differ() {
        let p = Path::new("/w/a.txt");
        assert_ne!(tmp_name(p), tmp_name(p));
    }
}

/// Folders every walk skips, besides what .gitignore says. The whole
/// `.govrun/` folder (spill, sessions, memory) is harness state, never a
/// search result; `read` still opens files there by explicit path.
pub(crate) fn skipped(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(name, ".git" | "target" | "node_modules" | ".govrun")
}

/// A gitignore-aware walker rooted at `root` that skips the folders above.
pub(crate) fn walker(root: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        .parents(true)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|e| !skipped(e.path()))
        .build()
}
