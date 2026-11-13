//! `@` in the input: a list of the workspace's files to put a path into
//! the message. The files are git's tracked files (`git ls-files`, run
//! directly, no shell), or, outside a repository, a bounded walk that
//! skips `.git`, `target`, `node_modules` and hidden folders. The mention
//! is plain text: the model reads the file with its own tools.

use std::path::Path;

use crate::list::{ListKind, ListOverlay, ListRow};

/// The most files the walk collects outside a repository.
pub const WALK_CAP: usize = 2000;

/// The most tracked files read from git.
pub const GIT_CAP: usize = 50_000;

/// The most rows the list shows for one filter.
pub const SHOWN_CAP: usize = 200;

/// The list's last row when it does not show every match.
pub const MORE_LINE: &str = "… more, keep typing";

/// The title of the `@` list.
pub const TITLE: &str = "files · type to filter, Tab or Enter inserts · Esc closes";

/// Folders the walk never enters (hidden ones neither).
const SKIPPED: &[&str] = &[".git", "target", "node_modules"];

/// Files over this size are not listed.
pub const MAX_BYTES: u64 = 1_048_576;

/// The rows the `@` list shows at once.
pub const ROWS: usize = 8;

/// The files and folders a mention can name, relative to the workspace
/// with `/`; a folder ends with `/`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Files {
    pub paths: Vec<String>,
    /// The size of each path in `paths` (a folder: 0), from its metadata.
    pub sizes: Vec<u64>,
    /// More files exist than were collected.
    pub truncated: bool,
}

/// The workspace's files: tracked files from git, else a bounded walk.
/// Only names and sizes are read; a file's contents never are.
pub fn workspace_files(ws: &Path) -> Files {
    git_files(ws).unwrap_or_else(|| walk(ws, WALK_CAP))
}

/// A size as the list shows it: `412 B`, `2.1 KB`, `0.9 MB`.
pub fn size_label(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    }
}

/// Whether a path names an image the model can be sent (png, jpeg, gif
/// or webp), by its extension.
pub fn is_image_name(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, e)| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp"
        )
    })
}

/// Git's file names turned into the list: each kept when it is a plain
/// file of at most [`MAX_BYTES`] outside the skipped folders, with its
/// folders added.
fn from_tracked(ws: &Path, names: Vec<String>, truncated: bool) -> Files {
    let mut all: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for n in names {
        if n.split('/').any(|c| SKIPPED.contains(&c)) {
            continue;
        }
        let Ok(m) = std::fs::symlink_metadata(ws.join(&n)) else {
            continue;
        };
        if !m.is_file() || m.len() > MAX_BYTES {
            continue;
        }
        let mut dir = String::new();
        for part in n.split('/').take(n.matches('/').count()) {
            dir.push_str(part);
            dir.push('/');
            all.entry(dir.clone()).or_insert(0);
        }
        all.insert(n, m.len());
    }
    let (paths, sizes) = all.into_iter().unzip();
    Files {
        paths,
        sizes,
        truncated,
    }
}

/// A name the list can show and the message can carry: no control
/// characters (a newline among them), so it can neither break the input
/// line nor reach the terminal as an escape.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(char::is_control)
}

/// `git ls-files` in `ws`, read until [`GIT_CAP`] names (the rest is not
/// read; git is stopped); `None` outside a repository or without git.
fn git_files(ws: &Path) -> Option<Files> {
    use std::io::{BufRead, BufReader, Read};
    let spawning = govrun_core::spawnlock::spawning();
    let mut child = std::process::Command::new("git")
        .current_dir(ws)
        .args(["-c", "core.fsmonitor=false", "ls-files", "-z", "--cached"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    drop(spawning);
    let mut reader = BufReader::new(child.stdout.take()?);
    let mut paths = Vec::new();
    let mut truncated = false;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        // One name, at most a path's length (a longer one is not a name).
        match (&mut reader).take(8192).read_until(0, &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        if buf.last() == Some(&0) {
            buf.pop();
        }
        let name = String::from_utf8_lossy(&buf);
        if !plain_name(&name) {
            continue;
        }
        if paths.len() >= GIT_CAP {
            truncated = true;
            break;
        }
        paths.push(name.into_owned());
    }
    if truncated {
        let _ = child.kill();
    }
    drop(reader);
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    if !ok && !truncated {
        return None;
    }
    Some(from_tracked(ws, paths, truncated))
}

/// Files and folders under `ws`, at most `cap`, links not followed,
/// build and hidden folders and files over [`MAX_BYTES`] skipped; sorted.
pub fn walk(ws: &Path, cap: usize) -> Files {
    let mut all: Vec<(String, u64)> = Vec::new();
    let mut truncated = false;
    let mut stack = vec![ws.to_path_buf()];
    'outer: while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();
        for e in entries {
            let Ok(ft) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if !plain_name(&name) {
                continue;
            }
            let is_dir = ft.is_dir();
            if is_dir && (name.starts_with('.') || SKIPPED.contains(&name.as_str())) {
                continue;
            }
            if !is_dir && !ft.is_file() {
                continue;
            }
            let size = if is_dir {
                0
            } else {
                match e.metadata() {
                    Ok(m) if m.len() <= MAX_BYTES => m.len(),
                    _ => continue,
                }
            };
            if all.len() >= cap {
                truncated = true;
                break 'outer;
            }
            if let Ok(rel) = e.path().strip_prefix(ws) {
                let mut rel = rel.to_string_lossy().replace('\\', "/");
                if is_dir {
                    rel.push('/');
                    subdirs.push(e.path());
                }
                all.push((rel, size));
            }
        }
        // Depth first, in name order.
        stack.extend(subdirs.into_iter().rev());
    }
    all.sort();
    let (paths, sizes) = all.into_iter().unzip();
    Files {
        paths,
        sizes,
        truncated,
    }
}

/// The most mentions that get a line.
const MENTION_CAP: usize = 20;

/// The `@path` words of `text` (a quoted path may hold spaces), in order,
/// without repeats. `@image` is the attachment word, not a mention.
fn mention_words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('@') {
        let before_ok = i == 0 || rest[..i].ends_with(char::is_whitespace);
        let after = &rest[i + 1..];
        if !before_ok {
            rest = after;
            continue;
        }
        let (word, tail) = if let Some(q) = after.strip_prefix('"') {
            match q.find('"') {
                Some(end) => (q[..end].to_string(), &q[end + 1..]),
                None => (String::new(), q),
            }
        } else {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            (after[..end].to_string(), &after[end..])
        };
        rest = tail;
        let word = if after.starts_with('"') {
            word
        } else {
            word.trim_end_matches([',', ';', ':', '!', '?', ')', '"', '\''])
                .to_string()
        };
        if word.is_empty() || word == "image" || out.contains(&word) {
            continue;
        }
        out.push(word);
        if out.len() >= MENTION_CAP {
            break;
        }
    }
    out
}

/// `p` with `.` and `..` folded away, or `None` when it climbs out of
/// its root.
fn fold(p: &Path) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    Some(out)
}

/// The line for one mention, or `None` when it names a place outside the
/// start folder (it stays text; the model's own read asks as usual).
/// Reads metadata only, never a file's contents.
fn mention_line(ws: &Path, word: &str) -> Option<String> {
    let shown = govrun_tui::sanitize(word).to_string();
    let rel = Path::new(word);
    let full = if rel.is_absolute() {
        rel.to_path_buf()
    } else {
        ws.join(rel)
    };
    let full = fold(&full)?;
    let root = fold(ws)?;
    if !full.starts_with(&root) {
        return None;
    }
    let Ok(meta) = std::fs::metadata(&full) else {
        return Some(format!("mentioned: {shown} (not found)"));
    };
    // A link inside the folder to somewhere outside is outside.
    let inside = match (full.canonicalize(), root.canonicalize()) {
        (Ok(f), Ok(r)) => f.starts_with(r),
        _ => true,
    };
    if !inside {
        return None;
    }
    if meta.is_dir() {
        let f = walk(&full, WALK_CAP);
        let n = f.paths.iter().filter(|p| !p.ends_with('/')).count();
        let plus = if f.truncated { "+" } else { "" };
        let unit = if n == 1 && plus.is_empty() {
            "file"
        } else {
            "files"
        };
        Some(format!("mentioned: {shown} (directory, {n}{plus} {unit})"))
    } else {
        Some(format!(
            "mentioned: {shown} (exists, {})",
            size_label(meta.len())
        ))
    }
}

/// `text` for the model: itself, then one `mentioned:` line per `@path`
/// in it. Nothing is added when `text` mentions nothing inside `ws`.
pub fn with_mentions(text: &str, ws: &Path) -> String {
    if text.starts_with('/') {
        return text.to_string();
    }
    let mut lines: Vec<String> = mention_words(text)
        .iter()
        .filter_map(|w| {
            let line = mention_line(ws, w)?;
            // A sentence's full stop is not part of the name. Windows opens
            // `api.rs.` as `api.rs`, so the name without it is tried first.
            match w.strip_suffix('.') {
                Some(t) if (cfg!(windows) || line.ends_with("(not found)")) && !t.is_empty() => {
                    mention_line(ws, t)
                        .filter(|l| !l.ends_with("(not found)"))
                        .or(Some(line))
                }
                _ => Some(line),
            }
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    lines.retain(|l| seen.insert(l.clone()));
    if lines.is_empty() {
        text.to_string()
    } else {
        format!("{text}\n{}", lines.join("\n"))
    }
}

/// `filter`'s characters appear in `path` in order (case ignored).
fn subsequence(path: &str, filter: &str) -> bool {
    let mut it = path.chars();
    filter.chars().all(|c| it.any(|p| p == c))
}

/// The paths matching `filter`: those holding it (case ignored) first,
/// then those holding its letters in order.
pub fn rank<'a>(paths: &'a [String], filter: &str) -> Vec<&'a String> {
    let f = filter.to_lowercase();
    if f.is_empty() {
        return paths.iter().collect();
    }
    let lower: Vec<String> = paths.iter().map(|p| p.to_lowercase()).collect();
    let mut out: Vec<&String> = paths
        .iter()
        .zip(&lower)
        .filter(|(_, l)| l.contains(&f))
        .map(|(p, _)| p)
        .collect();
    out.extend(
        paths
            .iter()
            .zip(&lower)
            .filter(|(_, l)| !l.contains(&f) && subsequence(l, &f))
            .map(|(p, _)| p),
    );
    out
}

/// `path` as it goes into the message: quoted when it holds a space.
pub fn quoted(path: &str) -> String {
    let path = govrun_tui::sanitize(path);
    if path.contains(char::is_whitespace) {
        format!("\"{path}\"")
    } else {
        path.to_string()
    }
}

/// The `@` list for `filter`: the ranked files, and [`MORE_LINE`] when
/// not every match is shown.
pub fn list(files: &Files, filter: &str) -> ListOverlay {
    let hits = rank(&files.paths, filter);
    let size_of: std::collections::HashMap<&str, u64> = files
        .paths
        .iter()
        .map(String::as_str)
        .zip(files.sizes.iter().copied())
        .collect();
    let mut rows: Vec<ListRow> = hits
        .iter()
        .take(SHOWN_CAP)
        .map(|p| {
            let shown = govrun_tui::sanitize(p);
            let note = if p.ends_with('/') {
                "folder".to_string()
            } else {
                size_of
                    .get(p.as_str())
                    .map_or(String::new(), |n| size_label(*n))
            };
            ListRow::item(&shown, &shown, &note)
        })
        .collect();
    if hits.len() > SHOWN_CAP || files.truncated {
        rows.push(ListRow {
            label: MORE_LINE.to_string(),
            ..ListRow::default()
        });
    }
    if files.paths.is_empty() {
        rows.push(ListRow {
            label: "no files found".to_string(),
            ..ListRow::default()
        });
    }
    let mut l = ListOverlay::new(ListKind::Mention, TITLE, rows)
        .filtering()
        .ranked();
    l.filter = filter.to_string();
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(p: &[&str]) -> Files {
        Files {
            paths: p.iter().map(|s| s.to_string()).collect(),
            truncated: false,
            ..Files::default()
        }
    }

    #[test]
    fn substring_hits_come_before_subsequence_hits() {
        let f = files(&["src/main.rs", "docs/MAIN.md", "src/mod_a_in.rs", "x.txt"]);
        let r: Vec<&str> = rank(&f.paths, "main").iter().map(|s| s.as_str()).collect();
        assert_eq!(r, vec!["src/main.rs", "docs/MAIN.md", "src/mod_a_in.rs"]);
    }

    #[test]
    fn a_path_with_a_space_is_quoted() {
        assert_eq!(quoted("a b.txt"), "\"a b.txt\"");
        assert_eq!(quoted("a.txt"), "a.txt");
    }

    #[test]
    fn the_walk_skips_hidden_and_build_folders_and_caps() {
        let d = tempfile::tempdir().unwrap();
        for p in [
            "a.txt",
            "src/lib.rs",
            ".git/config",
            ".hidden/x",
            "target/debug/bin",
            "node_modules/m/i.js",
            ".env.example",
        ] {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "").unwrap();
        }
        let f = walk(d.path(), WALK_CAP);
        assert_eq!(f.paths, vec![".env.example", "a.txt", "src/", "src/lib.rs"]);
        assert!(!f.truncated);
        let capped = walk(d.path(), 2);
        assert_eq!(capped.paths.len(), 2);
        assert!(capped.truncated);
        let l = list(&capped, "");
        assert_eq!(l.rows.last().unwrap().label, MORE_LINE);
        assert!(!l.rows.last().unwrap().enabled);
    }

    #[test]
    fn outside_a_repository_the_walk_answers() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("only.txt"), "").unwrap();
        let f = workspace_files(d.path());
        assert_eq!(f.paths, vec!["only.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn names_with_control_characters_are_skipped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("ok.txt"), "").unwrap();
        std::fs::write(d.path().join("bad\nname"), "").unwrap();
        std::fs::write(d.path().join("esc\u{1b}[31m"), "").unwrap();
        assert_eq!(walk(d.path(), WALK_CAP).paths, vec!["ok.txt"]);
    }

    #[test]
    fn folders_are_listed_and_big_files_are_not() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("docs/deep")).unwrap();
        std::fs::write(d.path().join("docs/deep/a.md"), vec![b'x'; 2200]).unwrap();
        std::fs::write(
            d.path().join("big.bin"),
            vec![0u8; (MAX_BYTES + 1) as usize],
        )
        .unwrap();
        let f = walk(d.path(), WALK_CAP);
        assert_eq!(f.paths, vec!["docs/", "docs/deep/", "docs/deep/a.md"]);
        let l = list(&f, "");
        assert_eq!(l.rows[0].note, "folder");
        assert_eq!(l.rows[2].note, "2.1 KB");
        assert_eq!(size_label(412), "412 B");
    }

    #[test]
    fn image_names_are_told_by_extension() {
        for n in ["a.png", "b.JPG", "c.jpeg", "d.gif", "e.webp"] {
            assert!(is_image_name(n), "{n}");
        }
        for n in ["a.svg", "png", "src/", "x.png.txt"] {
            assert!(!is_image_name(n), "{n}");
        }
    }

    #[test]
    fn mentions_are_listed_after_the_prompt_with_existence_and_size() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/api.rs"), vec![b'x'; 2150]).unwrap();
        std::fs::write(d.path().join("src/b.rs"), "").unwrap();
        std::fs::write(d.path().join("my file.txt"), "hi").unwrap();
        let ws = d.path();
        let out = with_mentions(
            "fix @src/api.rs and @src/missing.rs, then @src/ and @\"my file.txt\" see @src/api.rs. mail me@x.com",
            ws,
        );
        let mut lines = out.lines();
        assert!(lines.next().unwrap().starts_with("fix @src/api.rs and"));
        assert_eq!(
            lines.collect::<Vec<_>>(),
            vec![
                "mentioned: src/api.rs (exists, 2.1 KB)",
                "mentioned: src/missing.rs (not found)",
                "mentioned: src/ (directory, 2 files)",
                "mentioned: my file.txt (exists, 2 B)",
            ]
        );
        // Outside the start folder it stays text; `@image` is not a mention;
        // a prompt without mentions and a slash command are unchanged.
        let other = tempfile::tempdir().unwrap();
        let abs = format!(
            "look at @{} and @../x.txt and @image shot.png",
            other.path().display()
        );
        assert_eq!(with_mentions(&abs, ws), abs);
        assert_eq!(with_mentions("no mentions here", ws), "no mentions here");
        assert_eq!(with_mentions("/decide @diff", ws), "/decide @diff");
    }

    #[test]
    fn the_picker_never_reads_file_contents() {
        // The listing and the mention lines use metadata only: a file with
        // no read permission is listed with its size, and the code has no
        // call that opens a file.
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("secret.txt");
        std::fs::write(&f, vec![b'x'; 3000]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let files = workspace_files(d.path());
        assert_eq!(files.paths, vec!["secret.txt"]);
        assert_eq!(files.sizes, vec![3000]);
        assert_eq!(
            with_mentions("@secret.txt", d.path()),
            "@secret.txt\nmentioned: secret.txt (exists, 2.9 KB)"
        );
        let src = include_str!("mention.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
        for call in [
            "File::open",
            "fs::read(",
            "read_to_string",
            "fs::read_to",
            "OpenOptions",
        ] {
            assert!(!code.contains(call), "{call}");
        }
    }
}
