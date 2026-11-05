//! Text helpers: term extraction, the checks every stored or shown text
//! passes, file hashes.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

use govrun_learn::clean::{display, safe_text};
use sha2::{Digest, Sha256};

/// Words that say nothing about what a task is about.
const STOP_WORDS: [&str; 64] = [
    "a", "an", "the", "and", "or", "but", "if", "then", "else", "of", "to", "in", "on", "at", "by",
    "for", "with", "from", "into", "onto", "as", "is", "are", "was", "were", "be", "been", "it",
    "its", "this", "that", "these", "those", "we", "i", "you", "he", "she", "they", "them", "our",
    "my", "your", "me", "us", "do", "does", "did", "can", "could", "should", "would", "will",
    "please", "so", "not", "no", "all", "any", "some", "also", "just", "up", "out",
];

/// The terms of a task: lowercase, stop words out, identifiers and paths
/// kept whole (`src/auth/session.rs`, `parse_since`). Sorted, unique.
pub fn terms(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = BTreeSet::new();
    for raw in
        lower.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | ':')))
    {
        let t = raw.trim_matches(|c: char| matches!(c, '.' | ':' | '-' | '/'));
        if t.chars().count() < 2 || STOP_WORDS.contains(&t) {
            continue;
        }
        if t.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        out.insert(t.to_string());
    }
    out.into_iter().collect()
}

/// A term that names a file: has a `/` or an extension.
pub(crate) fn is_path_term(t: &str) -> bool {
    t.contains('/')
        || t.rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && (1..=5).contains(&ext.len()))
}

/// `text` as one safe stored line: no secret, no control character,
/// whitespace collapsed, capped at `cap` chars, then required to pass
/// [`safe_text`] (which also rejects anything a redaction touched, a
/// leading `#` and fences). `None` means drop it.
pub(crate) fn clean_line(text: &str, cap: usize) -> Option<String> {
    if govrun_tools::secrets::redact(text).1 > 0 || text.chars().any(char::is_control) {
        return None;
    }
    let one = display(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let capped: String = one.chars().take(cap).collect();
    safe_text(&capped).map(str::to_string)
}

/// A recorded outline fit to store and show: lines that would read as a
/// heading or open a fence are left out; any secret or control character
/// drops the whole outline. Capped at `cap` chars on a line boundary.
pub fn clean_outline(text: &str, cap: usize) -> Option<String> {
    if govrun_tools::secrets::redact(text).1 > 0 {
        return None;
    }
    let mut out = String::new();
    for line in text.lines() {
        let expanded = line.replace('\t', "  ");
        let body = expanded.trim_end();
        if body.chars().any(char::is_control) {
            return None;
        }
        let t = body.trim_start();
        if t.is_empty() || t.starts_with('#') || t.contains("```") || t.starts_with('`') {
            continue;
        }
        safe_text(t)?;
        if out.chars().count() + body.chars().count() + 1 > cap {
            break;
        }
        out.push_str(body);
        out.push('\n');
    }
    (!out.is_empty()).then_some(out)
}

/// A plain workspace-relative path (no root, no `..`).
pub(crate) fn safe_rel(p: &str) -> bool {
    !p.is_empty()
        && Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// `/` separators, no leading `./`.
pub(crate) fn norm_path(p: &str) -> String {
    p.replace('\\', "/").trim_start_matches("./").to_string()
}

/// Files larger than this are neither hashed nor outlined.
pub const MAX_FILE_BYTES: u64 = 1 << 20;
/// The hash recorded for a file above [`MAX_FILE_BYTES`]; never compared.
pub const LARGE: &str = "large";

/// SHA-256 of a file's content, hex; [`LARGE`] above [`MAX_FILE_BYTES`];
/// `None` when it cannot be read.
pub fn file_hash(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_FILE_BYTES {
        return Some(LARGE.to_string());
    }
    Some(hash_bytes(&fs::read(path).ok()?))
}

pub(crate) fn hash_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a workspace file holds, read only when `rel` is a plain relative
/// path that resolves (symlinks followed) to a regular file inside the
/// canonical workspace.
pub(crate) enum Inside {
    Bytes(Vec<u8>),
    Large,
    Missing,
}

pub(crate) fn read_inside(workspace: &Path, rel: &str) -> Inside {
    if !safe_rel(rel) {
        return Inside::Missing;
    }
    let (Ok(ws), Ok(real)) = (workspace.canonicalize(), workspace.join(rel).canonicalize()) else {
        return Inside::Missing;
    };
    if !real.starts_with(&ws) {
        return Inside::Missing;
    }
    match fs::metadata(&real) {
        Ok(m) if !m.is_file() => Inside::Missing,
        Ok(m) if m.len() > MAX_FILE_BYTES => Inside::Large,
        Ok(_) => fs::read(&real).map_or(Inside::Missing, Inside::Bytes),
        Err(_) => Inside::Missing,
    }
}

/// The hash of a workspace file as [`read_inside`] sees it.
pub(crate) fn hash_inside(workspace: &Path, rel: &str) -> Option<String> {
    match read_inside(workspace, rel) {
        Inside::Bytes(b) => Some(hash_bytes(&b)),
        Inside::Large => Some(LARGE.to_string()),
        Inside::Missing => None,
    }
}

/// Longest command or target kept, in chars.
pub const SHORT_CHARS: usize = 80;
/// Words of a command kept: the program and its leading arguments.
const SHORT_WORDS: usize = 4;

/// A command cut to its program and leading arguments, at most
/// [`SHORT_CHARS`] chars on a word boundary.
pub fn short_cmd(cmd: &str) -> String {
    let mut out = String::new();
    for w in cmd.split_whitespace().take(SHORT_WORDS) {
        let add = if out.is_empty() { w.len() } else { w.len() + 1 };
        if out.len() + add > SHORT_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    if out.is_empty() {
        out = cmd.chars().take(SHORT_CHARS).collect();
    }
    out
}

/// A URL cut to its scheme and host.
pub fn short_url(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    let out = if scheme.is_empty() {
        host.to_string()
    } else {
        format!("{scheme}://{host}")
    };
    out.chars().take(SHORT_CHARS).collect()
}

/// Any other target (a path) capped at [`SHORT_CHARS`] chars.
pub fn short_target(t: &str) -> String {
    t.chars().take(SHORT_CHARS).collect()
}
