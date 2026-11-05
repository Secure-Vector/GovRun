//! Lexical path matching: no file system access.

use std::path::{Component, Path, PathBuf};

/// Drops `.` from an absolute path. `None` when it holds `..`: behind a
/// symlinked folder `a/link/..` is not `a`, so no lexical collapse is safe.
fn clean_absolute(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(c.as_os_str())
            }
            Component::CurDir => {}
            Component::ParentDir => return None,
        }
    }
    Some(out)
}

/// `raw` relative to `workspace`, with `./` and `.` dropped. An absolute
/// path under the workspace becomes relative. `None` when the path escapes
/// the workspace or holds `..` anywhere (a symlinked folder makes `..`
/// ambiguous): such a path never matches anything.
pub fn normalise(workspace: &Path, raw: &Path) -> Option<PathBuf> {
    let rel: PathBuf = if raw.is_absolute() {
        let ws = clean_absolute(workspace)?;
        clean_absolute(raw)?.strip_prefix(&ws).ok()?.to_path_buf()
    } else {
        raw.to_path_buf()
    };
    let mut out = PathBuf::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    Some(out)
}

/// True when both paths normalise to the same place inside the workspace.
pub fn same_path(workspace: &Path, a: &Path, b: &Path) -> bool {
    match (normalise(workspace, a), normalise(workspace, b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}
