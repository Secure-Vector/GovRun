//! An MCP result that links a file the server just wrote in the workspace
//! (Playwright's `- [Snapshot](.playwright-mcp/page-….yml)`) carries the
//! file's text, so the model does not spend a round trip on `read`.
//!
//! A bare path counts as a link only on a `- <label>: <path>[#L<n>]` line
//! (`- New console entries: .playwright-mcp/console-….log#L1`), one word
//! with a folder and a file extension.
//!
//! Only a local (stdio) server's results, and a linked file only when all
//! hold: the link is a relative path with no `..`; no folder on the way
//! is a symlink; the file, opened once without following a link at its
//! end or waiting on a pipe, is a regular file with one name (no hard
//! link); this call wrote it (modified after the call started, with two
//! seconds' slack, and created after it, the start read from the file
//! system's own clock, where the platform keeps a creation time, else in
//! a root dot-folder this server's earlier results named); it is UTF-8 text, not an image; the gate's read checks pass
//! with no question ([`govrun_govern::Gate::quiet_read_ok`]); and it fits
//! in [`INLINE_MAX`] bytes for the whole call, first links first (the
//! rest stay links). The text is redacted like a `read`, appended before the
//! result is fenced as MCP output, and the paths go on the MCP call's own
//! audit row. `[mcp] inline_files = false` turns it off.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The most bytes of linked files one call carries.
pub const INLINE_MAX: usize = 24 * 1024;
/// The most links one result is searched for.
const LINKS_MAX: usize = 16;
/// The heading above the inlined files.
pub const HEADING: &str = "Linked files, inlined by the harness (MCP output):";

/// What one result gained: the text to append and the files read.
#[derive(Debug, Default)]
pub struct Inlined {
    pub text: String,
    pub paths: Vec<PathBuf>,
}

/// Whether `target` is a relative path that stays inside (no `..`, no
/// root, no scheme or drive).
fn relative(target: &str) -> bool {
    !target.is_empty()
        && !target.contains("://")
        && !target.contains(':')
        && !target.starts_with(['/', '\\', '#'])
        && Path::new(target)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// The path a `- <label>: <path>[#L<n>]` line names, when the value is
/// one word with a folder and a file extension (`.playwright-mcp/console-….log#L1`).
fn label_path(line: &str) -> Option<&str> {
    let rest = line.trim().strip_prefix("- ")?;
    let (label, value) = rest.split_once(": ")?;
    if label.trim().is_empty() || label.contains(['[', ']', '(', ')']) {
        return None;
    }
    let value = value.trim();
    let path = match value.rsplit_once("#L") {
        Some((p, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => p,
        _ => value,
    };
    let name = path.rsplit('/').next().unwrap_or("");
    (!path.contains(char::is_whitespace)
        && path.contains('/')
        && name.contains('.')
        && !name.starts_with('.')
        && relative(path))
    .then_some(path)
}

/// The relative paths of the markdown links (`[x](path)`) in `text`, and
/// of the bare paths on `- <label>: <path>` lines, in order, each once.
pub fn links(text: &str) -> Vec<String> {
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut rest = text;
    let mut at = 0usize;
    while let Some(i) = rest.find("](") {
        let after = &rest[i + 2..];
        let Some(end) = after.find(')') else { break };
        let target = after[..end].trim();
        if relative(target) {
            found.push((at + i, target.to_string()));
        }
        at += i + 2 + end;
        rest = &after[end..];
    }
    let mut start = 0usize;
    for line in text.split_inclusive('\n') {
        if let Some(p) = label_path(line) {
            found.push((start, p.to_string()));
        }
        start += line.len();
    }
    found.sort_by_key(|(i, _)| *i);
    let mut out: Vec<String> = Vec::new();
    for (_, t) in found {
        if !out.contains(&t) {
            out.push(t);
        }
        if out.len() >= LINKS_MAX {
            break;
        }
    }
    out
}

/// The linked files of `text` that may be inlined, read and redacted;
/// `None` when there is none. `ws` is the canonical workspace; `known`
/// the dot-folders at its root this server's earlier results named;
/// `read_ok` the gate's verdict on reading one file with no question.
/// Blocking: run it off the runtime thread.
pub fn inline(
    text: &str,
    ws: &Path,
    started: SystemTime,
    known: &[String],
    read_ok: impl Fn(&Path) -> bool,
) -> Option<Inlined> {
    let mut out = Inlined::default();
    let mut used = 0usize;
    for link in links(text) {
        let Some((path, body)) = one(ws, &link, started, known, &read_ok) else {
            continue;
        };
        if used + body.len() > INLINE_MAX {
            continue;
        }
        used += body.len();
        let (clean, _) = govrun_tools::secrets::redact(&body);
        out.text
            .push_str(&format!("\n--- {link} ---\n{}", clean.trim_end()));
        out.paths.push(path);
    }
    (!out.paths.is_empty()).then(|| Inlined {
        text: format!("\n\n{HEADING}{}", out.text),
        paths: out.paths,
    })
}

/// The dot-folder at the workspace root a link names (`.playwright-mcp`).
pub fn dot_dir(link: &str) -> Option<String> {
    let mut parts = Path::new(link)
        .components()
        .filter(|c| !matches!(c, Component::CurDir));
    let first = parts.next()?.as_os_str().to_str()?;
    (parts.next().is_some() && first.starts_with('.') && first.len() > 1).then(|| first.to_string())
}

/// Coarse filesystems keep modification times to the second or two.
const MTIME_SLACK: Duration = Duration::from_secs(2);
/// The time now as the file system would stamp a new file. A new file's
/// times come from the kernel's coarse clock, which on Linux can trail
/// `SystemTime::now()` by a tick; a call's start is taken from the same
/// clock so "created after the call started" needs no slack.
pub fn fs_now() -> SystemTime {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        "govrun-clock-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    );
    let path = std::env::temp_dir().join(name);
    let stamp = std::fs::File::create(&path)
        .and_then(|f| f.metadata())
        .and_then(|m| m.modified());
    let _ = std::fs::remove_file(&path);
    stamp.unwrap_or_else(|_| SystemTime::now())
}

/// Written by this call: modified after it started and, where the
/// platform keeps one, created after it; else in a dot-folder this
/// server's earlier results named (`in_known`).
fn written_by_call(
    modified: SystemTime,
    created: Option<SystemTime>,
    started: SystemTime,
    in_known: bool,
) -> bool {
    if modified + MTIME_SLACK < started {
        return false;
    }
    match created {
        Some(c) => c >= started,
        None => in_known,
    }
}

/// Opens `path` itself, never a link at its end, and never waits on a
/// pipe or a device.
fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: the link itself, not its target.
        o.custom_flags(0x0020_0000);
    }
    o.open(path)
}

/// One link's file and text, when every rule holds. The file is opened
/// once and checked on that handle, so it cannot change between the
/// checks and the read.
fn one(
    ws: &Path,
    link: &str,
    started: SystemTime,
    known: &[String],
    read_ok: &impl Fn(&Path) -> bool,
) -> Option<(PathBuf, String)> {
    let path = ws.join(link);
    // No symlink on any folder between the workspace and the file.
    let mut at = path.parent()?;
    while at != ws {
        if std::fs::symlink_metadata(at).ok()?.file_type().is_symlink() {
            return None;
        }
        at = at.parent()?;
    }
    if !read_ok(&path) {
        return None;
    }
    let file = open_no_follow(&path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file()
        || meta.file_type().is_symlink()
        || meta.len() as usize > INLINE_MAX
    {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return None;
        }
    }
    let in_known = dot_dir(link).is_some_and(|d| known.contains(&d));
    if !written_by_call(
        meta.modified().ok()?,
        meta.created().ok(),
        started,
        in_known,
    ) {
        return None;
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(&file, INLINE_MAX as u64 + 1),
        &mut bytes,
    )
    .ok()?;
    if bytes.len() > INLINE_MAX
        || bytes.contains(&0)
        || govrun_provider::images::sniff(&bytes).is_some()
    {
        return None;
    }
    let body = String::from_utf8(bytes).ok()?;
    Some((path, body))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    /// A call's start comes from the file system's own clock, so a file
    /// created right after it is never read as older than the start, and
    /// one from before the call never counts.
    #[test]
    fn a_file_created_right_after_the_start_stamp_counts_with_no_slack() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..50 {
            let started = super::fs_now();
            let p = dir.path().join(format!("f{i}"));
            std::fs::write(&p, "x").unwrap();
            let m = std::fs::metadata(&p).unwrap();
            let born = m.created().ok();
            assert!(
                super::written_by_call(m.modified().unwrap(), born, started, false)
                    || born.is_none(),
                "{i}: {born:?} before {started:?}"
            );
        }
        let started = SystemTime::now();
        let old = started - Duration::from_secs(60);
        assert!(!super::written_by_call(started, Some(old), started, false));
        assert!(!super::written_by_call(old, Some(started), started, false));
        assert!(!super::written_by_call(started, None, started, false));
        assert!(super::written_by_call(started, None, started, true));
        // One tick before the start is before the start: no slack.
        let tick = started - Duration::from_millis(4);
        assert!(!super::written_by_call(started, Some(tick), started, false));
    }

    #[test]
    fn only_relative_links_inside_are_taken() {
        let t = "- [Snapshot](.playwright-mcp/page.yml) [x](https://a.b/c) [y](/etc/hosts) \
                 [z](../up.txt) [w](C:\\x) [v](#frag) [u](./logs/c.log) [s](.playwright-mcp/page.yml)";
        assert_eq!(
            super::links(t),
            [".playwright-mcp/page.yml", "./logs/c.log"]
        );
    }

    #[test]
    fn a_bare_path_is_taken_only_on_a_label_line() {
        let t = "### Page\n- Page URL: http://127.0.0.1:8766/\n- Page Title: Chess\n\
                 - Console: 1 errors, 0 warnings\n### Snapshot r1\n\
                 - [Snapshot](.playwright-mcp/page-1.yml)\n### Events\n\
                 - New console entries: .playwright-mcp/console-1.log#L1\n\
                 see .playwright-mcp/other.log\n- Up: ../x/y.log\n- Abs: /etc/x.log\n\
                 - Dir: logs/\n- Plain: notes";
        assert_eq!(
            super::links(t),
            [
                ".playwright-mcp/page-1.yml",
                ".playwright-mcp/console-1.log"
            ]
        );
    }
}
