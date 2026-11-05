//! The repository map: every source file with its line count and top-level
//! symbols, so the model finds code without exploratory reads. Built with
//! govrun-tools' outline, cached at `.govrun/map.json` with each file's
//! mtime and size, and refreshed by re-outlining changed files only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use govrun_context::{Heuristic, TokenCounter};
use govrun_tools::outline;
use serde::{Deserialize, Serialize};

use crate::brief::rel;

/// Where the cache lives, relative to the workspace.
pub const MAP_PATH: &str = ".govrun/map.json";

/// Files larger than this are listed without an outline.
const OUTLINE_BYTES: u64 = 1024 * 1024;
/// Symbols shown per file.
const SYMBOLS_PER_FILE: usize = 8;
/// Symbols shown per directory in the whole-repo summary.
const SYMBOLS_PER_DIR: usize = 6;
const CACHE_VERSION: u32 = 1;
/// Files on the map at most; the walk stops there.
pub const MAX_FILES: usize = 20_000;

/// Extensions whose outline symbols go on the map.
const CODE: [&str; 13] = [
    "rs", "py", "pyi", "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "go", "md",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub mtime_ns: u64,
    pub size: u64,
    pub lines: u32,
    pub symbols: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Cache {
    version: u32,
    files: BTreeMap<String, FileEntry>,
}

#[derive(Debug, Clone)]
pub struct RepoMap {
    root: PathBuf,
    /// Workspace-relative path (with `/`) to entry.
    pub files: BTreeMap<String, FileEntry>,
    /// Files outlined by the last build or refresh.
    pub outlined: usize,
}

fn skipped(name: &str) -> bool {
    matches!(name, ".git" | "target" | "node_modules" | ".govrun")
}

fn stamp(meta: &std::fs::Metadata) -> (u64, u64) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    (mtime, meta.len())
}

/// Top-level symbols: those not inside an earlier symbol's range.
fn top_symbols(ext: &str, text: &str) -> Vec<String> {
    if !CODE.contains(&ext) {
        return Vec::new();
    }
    let syms = outline::symbols(ext, text);
    let mut out: Vec<String> = Vec::new();
    let mut open_until = 0usize;
    for s in &syms {
        if s.start <= open_until && open_until > 0 {
            continue;
        }
        open_until = s.end;
        if ext == "md" && s.kind != "h1" && s.kind != "h2" {
            continue;
        }
        let name = s.name.trim().to_string();
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// One file's entry; None for binaries and unreadable files.
fn outline_file(path: &Path, meta: &std::fs::Metadata) -> Option<FileEntry> {
    let (mtime_ns, size) = stamp(meta);
    if size > OUTLINE_BYTES {
        return Some(FileEntry {
            mtime_ns,
            size,
            lines: 0,
            symbols: Vec::new(),
        });
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    Some(FileEntry {
        mtime_ns,
        size,
        lines: text.lines().count() as u32,
        symbols: top_symbols(&ext, &text),
    })
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn depth(dir: &str) -> usize {
    if dir.is_empty() {
        0
    } else {
        dir.split('/').count()
    }
}

/// Steps up plus steps down between two directories.
fn distance(a: &str, b: &str) -> usize {
    let pa: Vec<&str> = if a.is_empty() {
        vec![]
    } else {
        a.split('/').collect()
    };
    let pb: Vec<&str> = if b.is_empty() {
        vec![]
    } else {
        b.split('/').collect()
    };
    let common = pa.iter().zip(&pb).take_while(|(x, y)| x == y).count();
    (pa.len() - common) + (pb.len() - common)
}

impl RepoMap {
    /// Loads the cache when there is one, refreshes it against the disk and
    /// saves it back.
    pub fn build(workspace: &Path) -> RepoMap {
        let files = std::fs::read_to_string(workspace.join(MAP_PATH))
            .ok()
            .and_then(|t| serde_json::from_str::<Cache>(&t).ok())
            .filter(|c| c.version == CACHE_VERSION)
            .map(|c| c.files)
            .unwrap_or_default();
        let mut map = RepoMap {
            root: crate::brief::canonical(workspace),
            files,
            outlined: 0,
        };
        map.refresh();
        map
    }

    /// Re-outlines new and changed files (mtime or size), drops removed
    /// ones, saves the cache; returns how many files were outlined.
    pub fn refresh(&mut self) -> usize {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut outlined = 0;
        let walk = ignore::WalkBuilder::new(&self.root)
            .hidden(false)
            .git_ignore(true)
            .git_exclude(true)
            .git_global(false)
            .parents(true)
            .require_git(false)
            .follow_links(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|e| !e.file_name().to_str().is_some_and(skipped))
            .build();
        for entry in walk.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if seen.len() >= MAX_FILES {
                break;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let key = rel(&self.root, entry.path());
            let (mtime, size) = stamp(&meta);
            if let Some(e) = self.files.get(&key)
                && e.mtime_ns == mtime
                && e.size == size
            {
                seen.insert(key);
                continue;
            }
            match outline_file(entry.path(), &meta) {
                Some(e) => {
                    outlined += 1;
                    self.files.insert(key.clone(), e);
                    seen.insert(key);
                }
                None => {
                    self.files.remove(&key);
                }
            }
        }
        let before = self.files.len();
        self.files.retain(|k, _| seen.contains(k));
        let removed = before - self.files.len();
        self.outlined = outlined;
        if outlined > 0 || removed > 0 || !self.root.join(MAP_PATH).is_file() {
            self.save();
        }
        outlined
    }

    fn save(&self) {
        let cache = Cache {
            version: CACHE_VERSION,
            files: self.files.clone(),
        };
        let path = self.root.join(MAP_PATH);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(&cache) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    fn file_line(path: &str, e: &FileEntry) -> String {
        let mut s = format!("{path} ({} lines)", e.lines);
        if !e.symbols.is_empty() {
            let shown: Vec<&str> = e
                .symbols
                .iter()
                .take(SYMBOLS_PER_FILE)
                .map(String::as_str)
                .collect();
            s.push_str(": ");
            s.push_str(&shown.join(", "));
            if e.symbols.len() > SYMBOLS_PER_FILE {
                s.push_str(", …");
            }
        }
        s
    }

    /// The map for the task at hand, within `budget_tokens`. With a focus
    /// set: the files of the focus directories, then the nearest ones,
    /// breadth-first; without: one line per directory.
    pub fn slice(&self, focus: &[PathBuf], budget_tokens: u32) -> String {
        let mut dirs: BTreeMap<&str, Vec<(&str, &FileEntry)>> = BTreeMap::new();
        for (p, e) in &self.files {
            dirs.entry(dir_of(p)).or_default().push((p.as_str(), e));
        }
        let focus_dirs: BTreeSet<String> = focus
            .iter()
            .map(|f| rel(&self.root, f))
            .map(|r| {
                if self.files.contains_key(&r) {
                    dir_of(&r).to_string()
                } else {
                    r.trim_end_matches('/').to_string()
                }
            })
            .collect();
        let head = "Repository map (path (lines): top-level symbols):";
        let mut out = head.to_string();
        let mut used = Heuristic.count(&out);
        let mut push = |line: String, out: &mut String| -> bool {
            let t = Heuristic.count(&line) + 1;
            if used + t > budget_tokens {
                return false;
            }
            used += t;
            out.push('\n');
            out.push_str(&line);
            true
        };
        if focus_dirs.is_empty() {
            for (d, files) in &dirs {
                let lines: u32 = files.iter().map(|(_, e)| e.lines).sum();
                let syms: Vec<&str> = files
                    .iter()
                    .flat_map(|(_, e)| e.symbols.iter().map(String::as_str))
                    .take(SYMBOLS_PER_DIR)
                    .collect();
                let name = if d.is_empty() { "." } else { d };
                let mut line = format!("{name}/ ({} files, {lines} lines)", files.len());
                if !syms.is_empty() {
                    line.push_str(": ");
                    line.push_str(&syms.join(", "));
                }
                if !push(line, &mut out) {
                    break;
                }
            }
        } else {
            let mut order: Vec<(usize, usize, &str)> = dirs
                .keys()
                .map(|d| {
                    let near = focus_dirs.iter().map(|f| distance(d, f)).min().unwrap_or(0);
                    (near, depth(d), *d)
                })
                .collect();
            order.sort();
            'outer: for (_, _, d) in order {
                for (p, e) in &dirs[d] {
                    if !push(Self::file_line(p, e), &mut out) {
                        break 'outer;
                    }
                }
            }
        }
        if out == head { String::new() } else { out }
    }
}
