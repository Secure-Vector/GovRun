//! Project instruction files a repository already has (`AGENTS.md` and
//! the like, named by `[brief] also`): read beside the brief, with the
//! brief's trust and inside the brief's token cap.
//!
//! Only files inside the workspace are read: each candidate is
//! canonicalised and must stay under the canonical workspace (a symlink
//! that leaves it is refused). Each is read up to [`MAX_FILE_BYTES`],
//! redacted, and clipped so all of them together fit what the brief left
//! of its cap.

use std::io::Read;
use std::path::{Path, PathBuf};

use govrun_context::{Heuristic, TokenCounter};

/// Most bytes read from one instruction file.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

/// One instruction file as it goes into the context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionFile {
    /// The path relative to the workspace, with `/` separators.
    pub path: String,
    /// The audit source: `instructions:<path>`.
    pub source: String,
    /// The redacted, clipped text.
    pub text: String,
    pub tokens: u32,
}

fn clip(text: &str, max: u32) -> String {
    if Heuristic.count(text) <= max {
        return text.to_string();
    }
    // About 3.5 characters per token, minus room for the marker; shorter
    // until the counter agrees.
    let mut keep = (max as usize * 7 / 2).saturating_sub(48);
    loop {
        let cut: String = text.chars().take(keep).collect();
        let out = format!("{cut}\n… (instructions truncated to {max} tokens)");
        if keep == 0 || Heuristic.count(&out) <= max {
            return if Heuristic.count(&out) <= max {
                out
            } else {
                String::new()
            };
        }
        keep = keep * 3 / 4;
    }
}

/// `dir/name` when it is a regular file whose canonical path is inside
/// `ws` (already canonical).
fn inside(ws: &Path, dir: &Path, name: &str) -> Option<PathBuf> {
    let p = dunce::canonicalize(dir.join(name)).ok()?;
    // A symlink must land on an allowed name too (never `AGENTS.md` ->
    // `server.key`).
    let target_ok = p
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(name_allowed);
    (target_ok && p.starts_with(ws) && p.is_file()).then_some(p)
}

/// True when `name` may be read as an instruction file: a plain file name
/// ending in `.md` or `.txt` (any case). The policy also refuses names the
/// safety floor treats as secrets; this check holds even for a caller that
/// skips the policy.
pub fn name_allowed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.contains(['/', '\\'])
        && name != "."
        && name != ".."
        && !name.chars().any(char::is_control)
        && (lower.ends_with(".md") || lower.ends_with(".txt"))
}

/// `O_NONBLOCK`, so opening a FIFO never waits for a writer.
#[cfg(any(target_os = "linux", target_os = "android"))]
const O_NONBLOCK: i32 = 0o4000;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const O_NONBLOCK: i32 = 0x4;

fn open_regular(p: &Path) -> Option<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(O_NONBLOCK);
    }
    let f = opts.open(p).ok()?;
    // The opened handle, not the path, must be a regular file.
    f.metadata().ok()?.is_file().then_some(f)
}

fn read_capped(p: &Path) -> Option<String> {
    let f = open_regular(p)?;
    let len = f.metadata().ok()?.len().min(MAX_FILE_BYTES);
    let mut buf = Vec::new();
    f.take(len).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The candidate files, in order: for each name, the one at the
/// workspace root; then for each name, the nearest one above `cwd` (from
/// `cwd` itself up to, not including, the root) when `cwd` is deeper
/// inside the workspace. Duplicates (one file reached twice) are dropped.
pub fn candidates(workspace: &Path, cwd: &Path, names: &[String]) -> Vec<PathBuf> {
    let Ok(ws) = dunce::canonicalize(workspace) else {
        return Vec::new();
    };
    let names: Vec<&String> = names.iter().filter(|n| name_allowed(n)).collect();
    let mut out: Vec<PathBuf> = Vec::new();
    for n in &names {
        if let Some(p) = inside(&ws, &ws, n)
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    let cwd = dunce::canonicalize(cwd).ok().filter(|c| c.starts_with(&ws));
    if let Some(cwd) = cwd {
        for n in &names {
            let mut dir = cwd.as_path();
            while dir != ws && dir.starts_with(&ws) {
                if let Some(p) = inside(&ws, dir, n) {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                    break;
                }
                match dir.parent() {
                    Some(d) => dir = d,
                    None => break,
                }
            }
        }
    }
    out
}

/// The instruction files named in `names` (plain file names), read for a
/// session in `workspace` started from `cwd`, sharing `budget` tokens (the
/// brief's cap less what the brief took). Empty files are skipped; once
/// the budget is spent the rest are dropped.
pub fn load(workspace: &Path, cwd: &Path, names: &[String], budget: u32) -> Vec<InstructionFile> {
    let Ok(ws) = dunce::canonicalize(workspace) else {
        return Vec::new();
    };
    let mut left = budget;
    let mut out = Vec::new();
    for p in candidates(&ws, cwd, names) {
        if left == 0 {
            break;
        }
        let Some(raw) = read_capped(&p) else {
            continue;
        };
        let (redacted, _) = govrun_core::secrets::redact(raw.trim());
        if redacted.is_empty() {
            continue;
        }
        let rel = p
            .strip_prefix(&ws)
            .unwrap_or(&p)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let text = clip(&format!("Project instructions ({rel}):\n{redacted}"), left);
        if text.is_empty() {
            break;
        }
        let tokens = Heuristic.count(&text);
        left = left.saturating_sub(tokens);
        out.push(InstructionFile {
            source: format!("instructions:{rel}"),
            path: rel,
            text,
            tokens,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        ["AGENTS.md", "CLAUDE.md", "GEMINI.md"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    fn ws() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = dunce::canonicalize(d.path()).unwrap();
        (d, p)
    }

    #[test]
    fn the_root_file_is_read() {
        let (_d, ws) = ws();
        std::fs::write(ws.join("AGENTS.md"), "Use tabs.\n").unwrap();
        let got = load(&ws, &ws, &names(), 4_000);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, "AGENTS.md");
        assert_eq!(got[0].source, "instructions:AGENTS.md");
        assert!(got[0].text.contains("Use tabs."));
    }

    #[test]
    fn the_nearest_nested_file_is_read_after_the_root() {
        let (_d, ws) = ws();
        std::fs::write(ws.join("CLAUDE.md"), "root rules").unwrap();
        std::fs::create_dir_all(ws.join("a/b/c")).unwrap();
        std::fs::write(ws.join("a/CLAUDE.md"), "far").unwrap();
        std::fs::write(ws.join("a/b/CLAUDE.md"), "near").unwrap();
        let got = load(&ws, &ws.join("a/b/c"), &names(), 4_000);
        let paths: Vec<&str> = got.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["CLAUDE.md", "a/b/CLAUDE.md"]);
    }

    #[test]
    fn the_budget_is_shared_and_none_is_off() {
        let (_d, ws) = ws();
        std::fs::write(ws.join("AGENTS.md"), "x ".repeat(5_000)).unwrap();
        std::fs::write(ws.join("CLAUDE.md"), "more").unwrap();
        let got = load(&ws, &ws, &names(), 300);
        let total: u32 = got.iter().map(|f| f.tokens).sum();
        assert!(total <= 300, "{total}");
        assert!(got[0].text.contains("truncated"));
        assert!(load(&ws, &ws, &names(), 0).is_empty());
        assert!(load(&ws, &ws, &[], 4_000).is_empty());
    }

    #[test]
    fn secrets_are_redacted() {
        let (_d, ws) = ws();
        let key = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
        std::fs::write(ws.join("AGENTS.md"), format!("key {key}")).unwrap();
        let got = load(&ws, &ws, &names(), 4_000);
        assert!(!got[0].text.contains(&key), "{}", got[0].text);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_outside_the_workspace_is_never_read() {
        let (_d, ws) = ws();
        let (_o, outside) = self::ws();
        std::fs::write(outside.join("AGENTS.md"), "outside").unwrap();
        std::os::unix::fs::symlink(outside.join("AGENTS.md"), ws.join("AGENTS.md")).unwrap();
        assert!(load(&ws, &ws, &names(), 4_000).is_empty());
        // A cwd outside the workspace adds nothing either.
        assert!(load(&ws, &outside, &names(), 4_000).is_empty());
    }

    #[test]
    fn only_text_files_are_read_even_without_the_policy() {
        let (_d, ws) = ws();
        std::fs::write(ws.join(".env"), "TOKEN=abc").unwrap();
        std::fs::write(ws.join("server.key"), "key").unwrap();
        let names = vec![".env".to_string(), "server.key".to_string()];
        assert!(load(&ws, &ws, &names, 4_000).is_empty());
        assert!(name_allowed("TEAM.txt") && name_allowed("Agents.MD"));
    }

    #[test]
    fn a_directory_named_like_the_file_is_ignored() {
        let (_d, ws) = ws();
        std::fs::create_dir(ws.join("AGENTS.md")).unwrap();
        assert!(load(&ws, &ws, &names(), 4_000).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_named_like_the_file_is_ignored_and_never_blocks() {
        let (_d, ws) = ws();
        let ok = std::process::Command::new("mkfifo")
            .arg(ws.join("AGENTS.md"))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let w = ws.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load(&w, &w, &names(), 4_000));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("returns");
        assert!(got.is_empty());
        // Opened directly, past the path check, it is still refused.
        assert!(open_regular(&ws.join("AGENTS.md")).is_none());
    }
}
