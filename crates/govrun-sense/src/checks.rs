//! Checks around `.govrun/brief.md`: the guard every brief write goes
//! through (never through a link, never outside the workspace), and the
//! brief problems `govrun doctor` prints.

use std::io;
use std::path::{Path, PathBuf};

use crate::brief::{BRIEF_PATH, Brief};

fn refuse(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg)
}

/// The absolute path of the brief when a write to it stays inside the
/// workspace: every component from the workspace down (`.govrun`) is a
/// real directory, not a link, and the brief itself, when it exists, is a
/// regular file, not a link. With `create`, a missing `.govrun` is made
/// (after its parent, the workspace, was checked); otherwise a missing
/// `.govrun` is an error. Nothing is written on a refusal.
pub fn guarded_brief_path(ws: &Path, create: bool) -> io::Result<PathBuf> {
    let rel = Path::new(BRIEF_PATH);
    let mut walk = ws.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    let (file, dirs) = comps
        .split_last()
        .ok_or_else(|| io::Error::other("the brief path is empty"))?;
    for c in dirs {
        walk.push(c);
        match std::fs::symlink_metadata(&walk) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(refuse(format!(
                    "{} is a link · the brief is never written through one, nothing changed",
                    walk.display()
                )));
            }
            Ok(m) if !m.is_dir() => {
                return Err(refuse(format!(
                    "{} is not a folder · nothing changed",
                    walk.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                std::fs::create_dir(&walk)?;
                // Re-check what was made: a link planted meanwhile is refused.
                let m = std::fs::symlink_metadata(&walk)?;
                if m.file_type().is_symlink() || !m.is_dir() {
                    return Err(refuse(format!(
                        "{} is not a plain folder · nothing changed",
                        walk.display()
                    )));
                }
            }
            Err(e) => return Err(e),
        }
    }
    walk.push(file);
    match std::fs::symlink_metadata(&walk) {
        Ok(m) if !m.file_type().is_file() => Err(refuse(
            "the brief is not a regular file (a link?) · nothing changed".to_string(),
        )),
        Ok(_) => Ok(walk),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(walk),
        Err(e) => Err(e),
    }
}

/// The most a brief may be; a larger file is ignored, and doctor says so.
pub const BRIEF_MAX_BYTES: u64 = 256 * 1024;

/// The brief's text, read only when its path passes the same guard as a
/// write (no link on the way, a regular file) and it is within
/// [`BRIEF_MAX_BYTES`], reading no more than that. `Ok(None)` when there is
/// no brief; an error names a link or an oversized file.
pub fn read_brief(ws: &Path) -> io::Result<Option<String>> {
    use std::io::Read;
    let path = match guarded_brief_path(ws, false) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    if len > BRIEF_MAX_BYTES {
        return Err(refuse(format!(
            "the brief is {} KiB, over the {} KiB cap · ignored",
            len / 1024,
            BRIEF_MAX_BYTES / 1024
        )));
    }
    let mut text = String::new();
    file.take(BRIEF_MAX_BYTES).read_to_string(&mut text)?;
    Ok(Some(text))
}

/// Human-readable problems with the workspace's brief, one line each, for
/// `govrun doctor` (the caller prefixes `brief: `): a brief reached through
/// a link or over the size cap, one that cannot be read or does not parse
/// (with its line), each command the parser dropped, each section it does
/// not know, and the check-first setting. Empty when there is no brief.
/// Every line is secret-redacted.
pub fn brief_problems(ws: &Path) -> Vec<String> {
    let text = match read_brief(ws) {
        Ok(Some(t)) => t,
        Ok(None) => return Vec::new(),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            return vec![format!("{e} · the harness ignores it")];
        }
        Err(e) => return vec![format!("{BRIEF_PATH} cannot be read: {e}")],
    };
    let mut out = Vec::new();
    match Brief::parse(&text) {
        Err(e) => out.push(format!("does not parse · {e} · the whole brief is ignored")),
        Ok(b) => {
            for w in &b.warnings {
                out.push(format!("command dropped · {w}"));
            }
            for s in &b.unknown_sections {
                out.push(format!(
                    "unknown section `## {s}` · its lines are ignored (Goal, Rules, Commands, Never touch, Structure, Options)"
                ));
            }
            out.push(if b.options.check_first {
                "check-first: on · a failing acceptance check comes before edits".to_string()
            } else {
                "check-first: off".to_string()
            });
        }
    }
    out.iter().map(|l| crate::parse::redacted(l)).collect()
}
