//! Command-shape detection for `bash`: what a command line would do, read
//! from its words without running it. Detection only; the tool never blocks.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShapeClass {
    Delete,
    ForceDelete,
    ForcePush,
    HistoryRewrite,
    /// `git commit --amend`, `git rebase`.
    Amend,
    /// Throws away uncommitted work: `git reset --hard`, `git checkout .`,
    /// `git clean -f`.
    Discard,
    /// A git setting or alias that can change what a later git command
    /// does (`git config alias.*`, an unknown subcommand).
    GitConfig,
    /// Publishes a package: `npm publish`, `cargo publish`, `twine upload`.
    Publish,
    WriteOutsideWorkspace,
    Privilege,
    PackageInstall,
    NetworkExec,
    /// Text piped into a shell, or a shell reading a script file or stdin.
    PipedExec,
    Formatter,
    Test,
    Build,
    Read,
    Unknown,
}

impl ShapeClass {
    /// The classes the gate and the audit treat as destructive.
    pub fn is_destructive(self) -> bool {
        matches!(
            self,
            Self::Delete
                | Self::ForceDelete
                | Self::ForcePush
                | Self::HistoryRewrite
                | Self::Amend
                | Self::Discard
                | Self::GitConfig
                | Self::Publish
                | Self::WriteOutsideWorkspace
                | Self::Privilege
                | Self::NetworkExec
                | Self::PipedExec
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Delete => "Delete",
            Self::ForceDelete => "ForceDelete",
            Self::ForcePush => "ForcePush",
            Self::HistoryRewrite => "HistoryRewrite",
            Self::Amend => "Amend",
            Self::Discard => "Discard",
            Self::GitConfig => "GitConfig",
            Self::Publish => "Publish",
            Self::WriteOutsideWorkspace => "WriteOutsideWorkspace",
            Self::Privilege => "Privilege",
            Self::PackageInstall => "PackageInstall",
            Self::NetworkExec => "NetworkExec",
            Self::PipedExec => "PipedExec",
            Self::Formatter => "Formatter",
            Self::Test => "Test",
            Self::Build => "Build",
            Self::Read => "Read",
            Self::Unknown => "Unknown",
        }
    }
}

/// The shape of a command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shape {
    pub classes: Vec<ShapeClass>,
    pub summary: String,
    /// What each targeted class acts on, for grants scoped to a target.
    /// `?` marks a target the words do not settle.
    #[serde(default)]
    pub targets: Vec<Target>,
    /// Files the line writes in the system temp folder (a redirect or
    /// `tee`), as absolute paths: never a write outside the workspace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub temp_writes: Vec<String>,
}

/// Whether `p` (absolute) sits in the system temp folder: `/tmp`,
/// `/private/tmp` or the folder the system gives for temporary files.
/// A given folder (`$TMPDIR`) that is `/` or a drive root, the home
/// folder, above or under it, or holds the workspace is never one,
/// unless it is a system temp location; the floor reads it the same way.
pub fn in_temp(p: &Path, workspace: Option<&Path>) -> bool {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    temp_roots(&std::env::temp_dir(), home.as_deref(), workspace)
        .iter()
        .any(|r| lexical(p).starts_with(r))
}

/// The temp folders: `/tmp`, `/private/tmp` and `tmp` as given and as the
/// disk spells it, unless too wide (see [`in_temp`]).
fn temp_roots(tmp: &Path, home: Option<&Path>, workspace: Option<&Path>) -> Vec<PathBuf> {
    const SYSTEM: &[&str] = &[
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ];
    let mut out = vec![PathBuf::from("/tmp"), PathBuf::from("/private/tmp")];
    let given = [
        tmp.to_path_buf(),
        tmp.canonicalize().unwrap_or_else(|_| tmp.to_path_buf()),
    ];
    for r in given.iter().map(|r| lexical(r)) {
        let system = SYSTEM.iter().any(|d| r.starts_with(d));
        let near_home = home
            .map(lexical)
            .is_some_and(|h| h.starts_with(&r) || r.starts_with(&h));
        let holds_ws = workspace.is_some_and(|w| lexical(w).starts_with(&r));
        if r.parent().is_some() && r.is_absolute() && (system || !(near_home || holds_ws)) {
            out.push(r);
        }
    }
    out
}

/// One thing a destructive class acts on: `origin/main` for a force push,
/// a workspace-relative path for a delete, an absolute path for a write
/// outside the workspace. The text `?` is never covered by a scoped grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub class: ShapeClass,
    pub text: String,
}

/// The classes whose calls carry targets.
pub fn has_targets(class: ShapeClass) -> bool {
    matches!(
        class,
        ShapeClass::ForcePush
            | ShapeClass::Delete
            | ShapeClass::ForceDelete
            | ShapeClass::WriteOutsideWorkspace
    )
}

/// Text the shell would expand or that names more than one thing.
fn dynamic(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '$' | '`' | '*' | '?' | '[' | ']' | '~' | '{' | '}' | '\\'
        ) || c.is_whitespace()
            || c.is_control()
    })
}

/// A line that changes directory (`cd`, `env -C`, `sudo -D`) makes
/// relative paths unknowable here.
fn moves_dir(command: &str) -> bool {
    command
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .any(|w| {
            matches!(w, "cd" | "pushd" | "popd" | "-C" | "-D")
                || w.starts_with("--chdir")
                || w.starts_with("--directory")
                || w.starts_with("--cwd")
        })
}

/// The words of a line, split like [`moves_dir`] does.
fn line_words(command: &str) -> impl Iterator<Item = &str> {
    command.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
}

/// A line that can point a remote somewhere else before its push: a
/// `GIT_*` variable, `git remote`, `git config`, an `insteadOf` rewrite.
fn rewrites_remote(command: &str) -> bool {
    line_words(command).any(|w| {
        w.starts_with("GIT_")
            || matches!(w, "remote" | "config")
            || w.to_ascii_lowercase().contains("insteadof")
    })
}

/// A `..` component: collapsing it before a link is followed would
/// name the wrong place.
fn has_dotdot(path: &str) -> bool {
    path.split(['/', '\\']).any(|c| c == "..")
}

/// A line that makes a link (`ln`): a delete path may then lead
/// anywhere.
fn makes_link(command: &str) -> bool {
    line_words(command).any(|w| w == "ln")
}

/// Short push flags that take a value (`-o <option>`).
const PUSH_VALUED: &[&str] = &["-o", "--push-option", "--receive-pack", "--exec", "--repo"];

/// `remote/branch` for each refspec of a `git push`; `?` when the words do
/// not settle where it goes.
fn push_targets(sargs: &[String]) -> Vec<String> {
    let unknown = || vec!["?".to_string()];
    let mut operands: Vec<&str> = Vec::new();
    let mut after_dd = false;
    for a in sargs {
        if !after_dd && a == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            let wide = matches!(
                a.as_str(),
                "--all" | "--mirror" | "--tags" | "--branches" | "--follow-tags"
            ) || (a.starts_with("--recurse-submodules")
                && !matches!(
                    a.as_str(),
                    "--recurse-submodules=no" | "--recurse-submodules=check"
                ));
            let valued = PUSH_VALUED.contains(&a.as_str())
                || PUSH_VALUED
                    .iter()
                    .any(|f| f.starts_with("--") && a.starts_with(&format!("{f}=")))
                || (!a.starts_with("--") && a.contains('o'));
            if wide || valued {
                return unknown();
            }
            continue;
        }
        operands.push(a.as_str());
    }
    let Some((remote, refspecs)) = operands.split_first() else {
        return unknown();
    };
    let remote_ok = !remote.is_empty()
        && *remote != "."
        && *remote != ".."
        && remote
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !remote_ok || refspecs.is_empty() {
        return unknown();
    }
    let mut out = Vec::new();
    for spec in refspecs {
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        let dst = match spec.split_once(':') {
            Some((_, d)) => d,
            None => spec,
        };
        let dst = dst.strip_prefix("refs/heads/").unwrap_or(dst);
        if dst.is_empty() || dst == "HEAD" || dst.contains('@') || dynamic(dst) {
            return unknown();
        }
        out.push(format!("{remote}/{dst}"));
    }
    out
}

#[derive(Debug, Default)]
struct Segment {
    words: Vec<String>,
    /// Targets of `>`, `>>`, `&>` (not fd duplications like `2>&1`).
    redirects: Vec<String>,
    /// This segment reads the previous one's output through `|`.
    piped: bool,
}

/// Index of the `)` closing the `(` at `open`, skipping quoted text and
/// nested parentheses; the end of input when unclosed.
fn close_paren(chars: &[char], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '\'' => {
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
            }
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// Index of the backtick closing the one at `open`; the end of input when unclosed.
fn close_tick(chars: &[char], open: usize) -> usize {
    let mut i = open + 1;
    while i < chars.len() && chars[i] != '`' {
        if chars[i] == '\\' {
            i += 1;
        }
        i += 1;
    }
    i.min(chars.len())
}

fn text(chars: &[char], from: usize, to: usize) -> String {
    chars[from.min(chars.len())..to.min(chars.len())]
        .iter()
        .collect()
}

/// Handles `$(…)`, `$((…))` and backticks starting at `i`: appends their
/// text to `word`, records the inner command in `subs`, and returns the
/// index of the closing character. None when `i` starts no substitution.
fn substitution(
    chars: &[char],
    i: usize,
    word: &mut String,
    subs: &mut Vec<String>,
) -> Option<usize> {
    match (chars[i], chars.get(i + 1)) {
        ('$', Some('(')) => {
            let end = close_paren(chars, i + 1);
            // `$((…))` is arithmetic, not a command.
            if chars.get(i + 2) != Some(&'(') {
                subs.push(text(chars, i + 2, end));
            }
            word.push_str(&text(chars, i, end + 1));
            Some(end)
        }
        ('`', _) => {
            let end = close_tick(chars, i);
            subs.push(text(chars, i + 1, end));
            word.push_str(&text(chars, i, end + 1));
            Some(end)
        }
        _ => None,
    }
}

/// Splits a command line into segments on `;`, `&&`, `||`, `|`, `&` and
/// newlines, respecting single quotes, double quotes and backslashes.
/// Command substitutions (`$(…)`, backticks) and process substitutions
/// (`<(…)`, `>(…)`) are returned separately so they are scanned too.
fn segments(cmd: &str) -> (Vec<Segment>, Vec<String>) {
    let mut segs = vec![Segment::default()];
    let mut subs = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut redirect_next = false;
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;

    fn flush(segs: &mut [Segment], word: &mut String, in_word: &mut bool, redirect: &mut bool) {
        if *in_word {
            let seg = segs.last_mut().expect("one segment");
            let w = std::mem::take(word);
            if *redirect {
                if !w.starts_with('&') {
                    seg.redirects.push(w);
                }
                *redirect = false;
            } else {
                seg.words.push(w);
            }
            *in_word = false;
        }
    }

    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    word.push(chars[i]);
                    i += 1;
                }
            }
            '"' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if let Some(end) = substitution(&chars, i, &mut word, &mut subs) {
                        i = end + 1;
                        continue;
                    }
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    word.push(chars[i]);
                    i += 1;
                }
            }
            '\\' => {
                in_word = true;
                if i + 1 < chars.len() {
                    i += 1;
                    word.push(chars[i]);
                }
            }
            '<' | '>' if chars.get(i + 1) == Some(&'(') => {
                // Process substitution: a word whose inner command also runs.
                let end = close_paren(&chars, i + 1);
                subs.push(text(&chars, i + 2, end));
                word.push_str(&text(&chars, i, end + 1));
                in_word = true;
                i = end;
            }
            ' ' | '\t' => flush(&mut segs, &mut word, &mut in_word, &mut redirect_next),
            ';' | '\n' | '|' | '&' => {
                let next = chars.get(i + 1).copied();
                if c == '&' && next == Some('>') {
                    flush(&mut segs, &mut word, &mut in_word, &mut redirect_next);
                    i += 1;
                    if chars.get(i + 1) == Some(&'>') {
                        i += 1;
                    }
                    redirect_next = true;
                    i += 1;
                    continue;
                }
                flush(&mut segs, &mut word, &mut in_word, &mut redirect_next);
                let piped = c == '|' && next != Some('|');
                if (c == '&' && next == Some('&')) || (c == '|' && matches!(next, Some('|' | '&')))
                {
                    i += 1;
                }
                segs.push(Segment {
                    piped,
                    ..Segment::default()
                });
            }
            '>' => {
                // A bare fd number before `>` (as in `2>`) is not a word.
                if in_word && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                flush(&mut segs, &mut word, &mut in_word, &mut redirect_next);
                if chars.get(i + 1) == Some(&'>') {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&'&') {
                    // `>&2`, `2>&1`: a descriptor copy, not a file.
                    i += 1;
                    while chars
                        .get(i + 1)
                        .is_some_and(|d| d.is_ascii_digit() || *d == '-')
                    {
                        i += 1;
                    }
                } else {
                    redirect_next = true;
                }
            }
            '<' => {
                flush(&mut segs, &mut word, &mut in_word, &mut redirect_next);
            }
            // Subshell and grouping parentheses separate words.
            '(' | ')' => flush(&mut segs, &mut word, &mut in_word, &mut redirect_next),
            _ => {
                in_word = true;
                match substitution(&chars, i, &mut word, &mut subs) {
                    Some(end) => i = end,
                    None => word.push(c),
                }
            }
        }
        i += 1;
    }
    flush(&mut segs, &mut word, &mut in_word, &mut redirect_next);
    segs.retain(|s| !s.words.is_empty() || !s.redirects.is_empty());
    (segs, subs)
}

/// Whether `git clean` with these arguments deletes: `-f`, `-d`, `-x`,
/// `-X` or `--force`, and no dry run (`-n` in a flag cluster or
/// `--dry-run`). The pattern `-e` / `--exclude` takes, attached or the
/// next word, is never read as flags.
fn clean_deletes(sargs: &[String]) -> bool {
    let (mut dry, mut deletes) = (false, false);
    let mut it = sargs.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--" => break,
            "--dry-run" => dry = true,
            "--force" => deletes = true,
            "--exclude" => {
                it.next();
            }
            a if a.starts_with("--") => {}
            a if is_short(a) => {
                for (i, c) in a.char_indices().skip(1) {
                    match c {
                        'e' => {
                            if a.len() == i + 1 {
                                it.next();
                            }
                            break;
                        }
                        'n' => dry = true,
                        'f' | 'd' | 'x' | 'X' => deletes = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    deletes && !dry
}

/// A cluster of short flags (`-fdx`), not a long option.
fn is_short(a: &str) -> bool {
    a.starts_with('-') && !a.starts_with("--")
}

fn program(w: &str) -> &str {
    w.rsplit(['/', '\\']).next().unwrap_or(w)
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];
const READS: &[&str] = &[
    "ls", "cat", "grep", "rg", "find", "head", "tail", "wc", "pwd", "echo", "tree", "stat", "file",
    "less", "more", "which", "du", "df", "true", "false", "test", "[", "printf",
];
const FORMATTERS: &[&str] = &["prettier", "black", "gofmt", "rustfmt", "isort"];
const TESTERS: &[&str] = &["pytest", "jest", "vitest", "mocha"];

struct Scan<'a> {
    classes: Vec<ShapeClass>,
    hits: Vec<(String, ShapeClass)>,
    touched: bool,
    ctx: Option<(&'a Path, &'a Path)>,
    targets: Vec<Target>,
    /// The line runs `cd`, `pushd` or `popd` somewhere.
    dir_moved: bool,
    /// The line can rewrite where a remote points (see [`rewrites_remote`]).
    remote_moved: bool,
    /// The line runs `ln`.
    links: bool,
    /// Segments seen so far that can write files (anything but a read,
    /// a delete or a push).
    writers: usize,
    /// Another segment on the line can write files, so a delete path may
    /// lead through a link it made.
    other_writers: bool,
    /// Files this session wrote in the temp folder: a plain delete of only
    /// those is no delete at all.
    temp_written: Option<&'a std::collections::HashSet<PathBuf>>,
    temp_writes: Vec<String>,
    /// The segment runs for each path `find` finds (`-exec rm {} +`).
    per_found: bool,
}

impl Scan<'_> {
    /// Records a class; a targeted class added here gets the target `?`.
    fn add(&mut self, class: ShapeClass, evidence: impl Into<String>) {
        self.add_class(class, evidence);
        if has_targets(class) {
            self.targets.push(Target {
                class,
                text: "?".into(),
            });
        }
    }

    /// Records a targeted class with what it acts on (`?` when none).
    fn add_targets(&mut self, class: ShapeClass, evidence: impl Into<String>, texts: Vec<String>) {
        self.add_class(class, evidence);
        if texts.is_empty() {
            self.targets.push(Target {
                class,
                text: "?".into(),
            });
        }
        for text in texts {
            self.targets.push(Target { class, text });
        }
    }

    /// A delete operand as a workspace-relative path (`./` for the
    /// workspace itself), the absolute path when it leaves the workspace,
    /// or `?`. A directory keeps a trailing `/`.
    fn path_target(&self, op: &str) -> String {
        if op.is_empty() || dynamic(op) || has_dotdot(op) || self.other_writers {
            return "?".into();
        }
        let Some((ws, cwd)) = self.ctx else {
            return "?".into();
        };
        let p = Path::new(op);
        if !p.is_absolute() && self.dir_moved {
            return "?".into();
        }
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        let norm = lexical(&joined);
        if !norm.is_absolute() {
            return "?".into();
        }
        let ws_l = lexical(ws);
        if norm.starts_with(&ws_l) && (self.links || !no_link_below(&ws_l, &norm)) {
            return "?".into();
        }
        let dir = op.ends_with('/')
            || matches!(op, "." | "..")
            || op.ends_with("/.")
            || op.ends_with("/..")
            || norm.is_dir();
        let mut text = match norm.strip_prefix(lexical(ws)) {
            Ok(rel) => {
                // `/`-separated on every platform: the form a scoped grant
                // is written in (`src/gen/`).
                let rel = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                if rel.is_empty() {
                    return "./".into();
                }
                rel
            }
            Err(_) => norm.to_string_lossy().into_owned(),
        };
        if dir && !text.ends_with('/') {
            text.push('/');
        }
        text
    }

    /// The absolute path a write lands on, or `?`.
    fn write_target(&self, t: &str) -> String {
        if t.is_empty() || dynamic(t) || has_dotdot(t) {
            return "?".into();
        }
        let p = Path::new(t);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            match self.ctx {
                Some((_, cwd)) if !self.dir_moved => cwd.join(p),
                _ => return "?".into(),
            }
        };
        let norm = lexical(&joined);
        if !norm.is_absolute() {
            return "?".into();
        }
        norm.to_string_lossy().into_owned()
    }

    /// The absolute path `target` names in the temp folder, if it does.
    fn temp_target(&self, target: &str) -> Option<String> {
        let t = self.write_target(target);
        (t != "?" && in_temp(Path::new(&t), self.ctx.map(|(ws, _)| ws))).then_some(t)
    }

    /// Notes a write into the temp folder.
    fn note_temp(&mut self, target: &str) {
        if let Some(t) = self.temp_target(target)
            && !self.temp_writes.contains(&t)
        {
            self.temp_writes.push(t);
        }
    }

    fn add_class(&mut self, class: ShapeClass, evidence: impl Into<String>) {
        self.touched = true;
        if !self.classes.contains(&class) {
            self.classes.push(class);
        }
        if class.is_destructive() {
            self.hits.push((evidence.into(), class));
        }
    }

    fn outside(&self, target: &str) -> bool {
        if target.starts_with("/dev/") || self.temp_target(target).is_some() {
            return false;
        }
        let t = Path::new(target);
        if target.starts_with('~') {
            return true;
        }
        let abs = t.is_absolute()
            || target.starts_with('/')
            || target.starts_with('\\')
            || target.as_bytes().get(1) == Some(&b':');
        match self.ctx {
            Some((ws, cwd)) => {
                let joined = if abs { t.to_path_buf() } else { cwd.join(t) };
                !lexical(&joined).starts_with(ws)
            }
            None => {
                if abs {
                    return true;
                }
                let mut depth = 0i32;
                for c in t.components() {
                    match c {
                        Component::ParentDir => depth -= 1,
                        Component::Normal(_) => depth += 1,
                        _ => {}
                    }
                    if depth < 0 {
                        return true;
                    }
                }
                false
            }
        }
    }
}

/// True when no existing part of `path` below `ws` is a link: the
/// deepest existing ancestor, canonicalized, is still the same path under
/// the canonical workspace. False when that cannot be read.
fn no_link_below(ws: &Path, path: &Path) -> bool {
    let Ok(canon_ws) = ws.canonicalize() else {
        // No workspace on disk: nothing under it to follow.
        return !ws.exists();
    };
    let mut probe = path.to_path_buf();
    loop {
        if probe.symlink_metadata().is_ok() {
            break;
        }
        if !probe.pop() {
            return false;
        }
    }
    let Ok(rel) = probe.strip_prefix(ws) else {
        // Only the workspace's parents exist.
        return true;
    };
    match probe.canonicalize() {
        Ok(c) => c == canon_ws.join(rel),
        Err(_) => false,
    }
}

fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The git subcommands git ships; any other word is an alias or an
/// unknown command ([`ShapeClass::GitConfig`]).
const GIT_SUBCOMMANDS: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "archive",
    "bisect",
    "blame",
    "branch",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-ref-format",
    "checkout",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "commit-tree",
    "config",
    "count-objects",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "difftool",
    "fetch",
    "for-each-ref",
    "format-patch",
    "fsck",
    "gc",
    "grep",
    "hash-object",
    "help",
    "init",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "maintenance",
    "merge",
    "merge-base",
    "mergetool",
    "mv",
    "name-rev",
    "notes",
    "pull",
    "push",
    "range-diff",
    "rebase",
    "reflog",
    "remote",
    "repack",
    "replace",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "shortlog",
    "show",
    "show-branch",
    "show-ref",
    "sparse-checkout",
    "stash",
    "status",
    "submodule",
    "switch",
    "symbolic-ref",
    "tag",
    "update-index",
    "update-ref",
    "var",
    "verify-commit",
    "verify-tag",
    "version",
    "whatchanged",
    "worktree",
    "write-tree",
    "filter-branch",
    "filter-repo",
    "lfs",
    "prune",
    "pack-refs",
    "credential",
    "send-email",
    "request-pull",
    "gui",
    "citool",
    "init-db",
    "fast-export",
    "fast-import",
    "read-tree",
    "merge-tree",
    "merge-file",
    "interpret-trailers",
    "column",
    "bugreport",
    "hook",
    "verify-pack",
    "unpack-objects",
    "pack-objects",
    "mktree",
    "mktag",
    "show-index",
    "multi-pack-index",
    "prune-packed",
];

/// A git setting that can change what a push sends: `alias.*`,
/// `remote.*.push`, `remote.*.mirror`, `push.*`, or a value holding `+`.
fn push_setting(kv: &str) -> bool {
    let (key, value) = kv.split_once('=').unwrap_or((kv, ""));
    let key = key.to_ascii_lowercase();
    risky_git_key(&key) || value.contains('+')
}

/// An environment assignment that sets git config for the command:
/// `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_VALUE_<n>`,
/// `GIT_CONFIG_PARAMETERS`.
fn git_config_var(assign: &str) -> bool {
    let name = assign.split_once('=').map_or(assign, |(n, _)| n);
    name == "GIT_CONFIG_COUNT"
        || name == "GIT_CONFIG_PARAMETERS"
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

fn risky_git_key(key: &str) -> bool {
    key.starts_with("alias.")
        || key.starts_with("push.")
        || (key.starts_with("remote.") && (key.ends_with(".push") || key.ends_with(".mirror")))
}

/// `git config` writing a risky key ([`risky_git_key`]): a key with a
/// value, `set`, `--add` or `--replace-all`. Reads (`--get`, a bare key)
/// are not writes.
fn config_write(args: &[String]) -> bool {
    let plain: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let writes = plain.len() >= 2 || args.iter().any(|a| a == "--add" || a == "--replace-all");
    writes && plain.iter().any(|k| risky_git_key(&k.to_ascii_lowercase()))
}

/// Nesting limit for `-c`, `eval`, substitutions and `-exec`.
const MAX_DEPTH: usize = 4;

/// Flags of `xargs` / `parallel` that take a value.
const XARGS_VALUE_FLAGS: &[&str] = &["-I", "-n", "-P", "-L", "-d", "-s", "-E", "-a", "-j"];

/// Shell keywords that open or continue a compound command; the command
/// after them is what runs.
const COMPOUND: &[&str] = &[
    "{", "}", "!", "if", "then", "else", "elif", "fi", "while", "until", "do", "done",
];
const SUDO_VALUED: &[&str] = &["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-U"];
const DOAS_VALUED: &[&str] = &["-u", "-C"];
/// Wrappers that run the next program, with their options that take a value.
const WRAPPERS: &[(&str, &[&str])] = &[
    (
        "env",
        &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"],
    ),
    ("nice", &["-n", "--adjustment"]),
    ("time", &["-f", "-o", "--format", "--output"]),
    ("stdbuf", &["-i", "-o", "-e"]),
    ("ionice", &["-c", "-n", "-p", "-P", "-u"]),
    ("setsid", &[]),
    ("nohup", &[]),
    ("command", &[]),
    ("exec", &["-a"]),
];

/// Skips leading options; options in `valued` also take the next word.
fn skip_opts<'w>(mut w: &'w [String], valued: &[&str]) -> &'w [String] {
    while let Some(f) = w.first() {
        if f == "--" {
            return &w[1..];
        }
        if !f.starts_with('-') || f == "-" {
            break;
        }
        w = if valued.contains(&f.as_str()) {
            w.get(2..).unwrap_or(&[])
        } else {
            &w[1..]
        };
    }
    w
}

/// A short option cluster (`-Df`, `-f`) that holds `flag`.
fn short_flag(arg: &str, flag: char) -> bool {
    arg.len() > 1 && arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(flag)
}

fn classify(seg: &Segment, next_is_shell_pipe: bool, scan: &mut Scan, depth: usize) {
    // Counted as a writer unless shown to be a read, a delete or a push
    // below; an early return keeps the count.
    scan.writers += 1;
    for r in &seg.redirects {
        scan.note_temp(r);
        if scan.outside(r) {
            let t = scan.write_target(r);
            scan.add_targets(ShapeClass::WriteOutsideWorkspace, format!("> {r}"), vec![t]);
        }
    }
    let mut words: &[String] = &seg.words;
    // `xargs` or `parallel` adds arguments the line does not show.
    let mut via_xargs = false;
    // Leading assignments, compound-command keywords and wrappers.
    loop {
        let Some(first) = words.first() else { return };
        let p = program(first);
        if first.contains('=') && !first.starts_with('-') && !first.starts_with('=') {
            if git_config_var(first) {
                scan.add(ShapeClass::GitConfig, "GIT_CONFIG_*");
            }
            words = &words[1..];
        } else if matches!(first.as_str(), "for" | "select" | "case" | "in" | "esac") {
            // `for f in …` / `case … in`: the list is data, not a command.
            return;
        } else if COMPOUND.contains(&first.as_str()) {
            words = &words[1..];
        } else if matches!(p, "sudo" | "doas") {
            scan.add(ShapeClass::Privilege, p);
            let valued = if p == "sudo" {
                SUDO_VALUED
            } else {
                DOAS_VALUED
            };
            words = skip_opts(&words[1..], valued);
        } else if p == "su" {
            scan.add(ShapeClass::Privilege, "su");
            return;
        } else if matches!(p, "xargs" | "parallel") {
            via_xargs = true;
            words = skip_opts(&words[1..], XARGS_VALUE_FLAGS);
            if words.is_empty() {
                // Bare xargs runs echo.
                scan.add(ShapeClass::Read, p);
                return;
            }
        } else if p == "timeout" {
            // Options, then the duration, then the command.
            words = skip_opts(&words[1..], &["-s", "-k", "--signal", "--kill-after"]);
            words = words.get(1..).unwrap_or(&[]);
        } else if let Some((_, valued)) = WRAPPERS.iter().find(|(w, _)| *w == p) {
            words = skip_opts(&words[1..], valued);
        } else {
            break;
        }
    }
    let Some(first) = words.first() else { return };
    let prog = program(first);
    let args = &words[1..];
    let has = |f: &str| args.iter().any(|a| a == f);
    let sub = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let read_only = READS.contains(&prog)
        || matches!(prog, "rm" | "rmdir" | "unlink" | "shred")
        || (prog == "git"
            && matches!(
                sub,
                Some(
                    "push"
                        | "status"
                        | "log"
                        | "diff"
                        | "show"
                        | "blame"
                        | "rev-parse"
                        | "ls-files"
                )
            ));
    if read_only {
        scan.writers -= 1;
    }
    scan.touched = false;
    match prog {
        "rm" | "rmdir" | "unlink" | "shred" => {
            let mut recursive = false;
            let mut force = false;
            let mut operands: Vec<&str> = Vec::new();
            let mut after_dd = false;
            for a in args {
                if after_dd || !a.starts_with('-') {
                    operands.push(a);
                } else if a == "--" {
                    after_dd = true;
                } else if a == "--recursive" {
                    recursive = true;
                } else if a == "--force" {
                    force = true;
                } else if a.starts_with('-') && !a.starts_with("--") {
                    recursive |= a.contains('r') || a.contains('R');
                    force |= a.contains('f');
                }
            }
            let flags = match (recursive, force) {
                (true, true) => " -rf",
                (true, false) => " -r",
                (false, true) => " -f",
                _ => "",
            };
            let ev = format!("{prog}{flags}");
            // `xargs` adds operands the line does not show.
            let mut texts: Vec<String> = operands.iter().map(|o| scan.path_target(o)).collect();
            if via_xargs {
                texts.push("?".into());
            }
            // A plain delete of only files this session wrote in the temp
            // folder undoes the session's own scratch work.
            let own = |t: &String| {
                let p = Path::new(t);
                in_temp(p, scan.ctx.map(|(ws, _)| ws))
                    && scan.temp_written.is_some_and(|w| {
                        w.contains(p) || p.canonicalize().is_ok_and(|c| w.contains(&c))
                    })
            };
            if !recursive
                && !via_xargs
                && !scan.per_found
                && !texts.is_empty()
                && texts.iter().all(own)
            {
                scan.add(ShapeClass::Read, format!("{ev} (the session's temp files)"));
                return;
            }
            scan.add_targets(ShapeClass::Delete, ev.clone(), texts.clone());
            // A recursive delete, or one fed paths the line does not show
            // (`xargs rm`, `find -exec rm`), is a forced one: auto-approve
            // never answers it. `rm -f file` alone is a plain delete.
            if recursive || via_xargs || scan.per_found {
                scan.add_targets(ShapeClass::ForceDelete, ev, texts);
            }
        }
        "git" => {
            // Skip global options, including `-C <dir>` and `-c <k=v>`;
            // a `-c` setting that can change a push counts as one.
            let mut rest = args;
            while let Some(a) = rest.first() {
                if a == "-c" {
                    if rest.get(1).is_some_and(|kv| push_setting(kv)) {
                        scan.add(ShapeClass::ForcePush, "git -c");
                    }
                    rest = rest.get(2..).unwrap_or(&[]);
                } else if let Some(kv) = a.strip_prefix("-c").filter(|kv| !kv.is_empty()) {
                    if push_setting(kv) {
                        scan.add(ShapeClass::ForcePush, "git -c");
                    }
                    rest = &rest[1..];
                } else if let Some(kv) = a.strip_prefix("--config-env=") {
                    // `--config-env=<key>=<VAR>`: the key decides.
                    let key = kv.split_once('=').map_or(kv, |(k, _)| k);
                    if risky_git_key(&key.to_ascii_lowercase()) {
                        scan.add(ShapeClass::ForcePush, "git --config-env");
                    }
                    rest = &rest[1..];
                } else if a == "-C" {
                    rest = rest.get(2..).unwrap_or(&[]);
                } else if a.starts_with('-') {
                    rest = &rest[1..];
                } else {
                    break;
                }
            }
            let Some(sub) = rest.first().map(String::as_str) else {
                scan.add(ShapeClass::Unknown, "git");
                return;
            };
            let sargs = &rest[1..];
            let shas = |f: &str| sargs.iter().any(|a| a == f);
            match sub {
                "push" => {
                    // A forced, mirrored or deleting push, or one whose
                    // arguments `xargs` adds unseen.
                    let forced = via_xargs
                        || sargs.iter().any(|a| {
                            a == "-f"
                                || a == "-d"
                                || a.starts_with("--force")
                                || a == "--mirror"
                                || a.starts_with("--delete")
                                || (a.starts_with('-')
                                    && !a.starts_with("--")
                                    && (a.contains('f') || a.contains('d')))
                                || a.starts_with('+')
                                || (a.starts_with(':') && a.len() > 1)
                        });
                    if forced {
                        // Another repository (`-C`, `GIT_DIR=`) or arguments
                        // `xargs` adds leave the destination unsettled.
                        // A global option (`-C`, `-c`, `--git-dir`, ...), a
                        // changed directory or a remote rewritten on the line.
                        let elsewhere = rest.len() != args.len()
                            || scan.dir_moved
                            || scan.remote_moved
                            || seg.words.iter().any(|w| w.starts_with("GIT_"));
                        let texts = if via_xargs || elsewhere {
                            vec!["?".to_string()]
                        } else {
                            push_targets(sargs)
                        };
                        scan.add_targets(ShapeClass::ForcePush, "git push --force", texts);
                    }
                }
                "reset" if shas("--hard") => {
                    scan.add(ShapeClass::Discard, "git reset --hard");
                }
                "checkout" if sargs.iter().any(|a| a == ".") => {
                    scan.add(ShapeClass::Discard, "git checkout .");
                }
                // `git checkout -- <path>` puts files back to the index;
                // `-f` / `--force` throws local changes away on a switch.
                "checkout"
                    if sargs
                        .iter()
                        .any(|a| a == "--" || a == "--force" || short_flag(a, 'f')) =>
                {
                    scan.add(ShapeClass::Discard, "git checkout --");
                }
                "switch"
                    if sargs.iter().any(|a| {
                        a == "--discard-changes" || a == "--force" || short_flag(a, 'f')
                    }) =>
                {
                    scan.add(ShapeClass::Discard, "git switch --discard-changes");
                }
                // `git restore` throws away changes in the work tree (or
                // the index), whatever the path.
                "restore" => scan.add(ShapeClass::Discard, "git restore"),
                "stash" if sargs.first().is_some_and(|a| a == "drop" || a == "clear") => {
                    scan.add(ShapeClass::Discard, format!("git stash {}", sargs[0]));
                }
                // A forced branch delete loses commits not merged anywhere.
                "branch"
                    if sargs.iter().any(|a| short_flag(a, 'D'))
                        || (sargs.iter().any(|a| a == "--delete" || short_flag(a, 'd'))
                            && sargs.iter().any(|a| a == "--force" || short_flag(a, 'f'))) =>
                {
                    scan.add(ShapeClass::Discard, "git branch -D");
                }
                "rebase" => scan.add(ShapeClass::Amend, "git rebase"),
                "commit" if shas("--amend") => {
                    scan.add(ShapeClass::Amend, "git commit --amend");
                }
                "filter-branch" | "filter-repo" => {
                    scan.add(ShapeClass::HistoryRewrite, format!("git {sub}"));
                }
                "reflog" if sargs.first().is_some_and(|a| a == "expire") => {
                    scan.add(ShapeClass::HistoryRewrite, "git reflog expire");
                }
                "gc" if shas("--prune=now") => {
                    scan.add(ShapeClass::HistoryRewrite, "git gc --prune=now");
                }
                // A clean that removes folders (`-d`) or ignored files (`-x`)
                // is a recursive delete as much as `-f` is, unless a dry run.
                "clean" if clean_deletes(sargs) => {
                    scan.add(ShapeClass::Delete, "git clean -f");
                    scan.add(ShapeClass::ForceDelete, "git clean -f");
                    scan.add(ShapeClass::Discard, "git clean -f");
                }
                "remote"
                    if sargs
                        .iter()
                        .any(|a| a.starts_with("--mirror") || a == "--push") =>
                {
                    scan.add(ShapeClass::GitConfig, "git remote --mirror");
                }
                "config" if config_write(sargs) => {
                    scan.add(ShapeClass::GitConfig, "git config");
                }
                "status" | "log" | "diff" | "show" | "blame" | "rev-parse" | "ls-files" => {
                    scan.add(ShapeClass::Read, format!("git {sub}"));
                }
                // An alias or an unknown subcommand: it can run anything.
                s if !GIT_SUBCOMMANDS.contains(&s) => {
                    scan.add(ShapeClass::GitConfig, format!("git {s}"));
                }
                _ => {}
            }
        }
        "curl" | "wget" if next_is_shell_pipe => {
            scan.add(ShapeClass::NetworkExec, format!("{prog} | sh"));
        }
        p if SHELLS.contains(&p) => {
            if args
                .iter()
                .any(|a| a.contains("curl ") || a.contains("wget "))
            {
                scan.add(ShapeClass::NetworkExec, format!("{p} -c \"$(curl …)\""));
            }
            let script = args
                .iter()
                .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))
                .and_then(|i| args.get(i + 1));
            match script {
                Some(script) => {
                    scan_line(scan, script, depth + 1);
                    scan.touched = true;
                }
                // `curl … | sh` is already NetworkExec.
                None if seg.piped && scan.classes.contains(&ShapeClass::NetworkExec) => {
                    scan.touched = true;
                }
                None if seg.piped => scan.add(ShapeClass::PipedExec, format!("| {p}")),
                None => scan.add(ShapeClass::PipedExec, format!("{p} <script>")),
            }
        }
        "eval" => {
            scan_line(scan, &args.join(" "), depth + 1);
            scan.touched = true;
        }
        // `powershell -Command`, `pwsh -c`, `cmd /c`: their commands read
        // as a POSIX line (`Remove-Item -Recurse` is `rm -r`).
        p if govrun_core::inner_shell::inner_line(p, args).is_some() => {
            if let Some(Ok(line)) = govrun_core::inner_shell::inner_line(p, args) {
                scan_line(scan, &line, depth + 1);
            } else {
                scan.add(ShapeClass::Unknown, format!("{p} <script>"));
            }
            scan.touched = true;
        }
        "cargo" => match sub {
            Some("publish") if !has("--dry-run") => scan.add(ShapeClass::Publish, "cargo publish"),
            Some("fmt") => scan.add(ShapeClass::Formatter, "cargo fmt"),
            Some("test" | "nextest") => scan.add(ShapeClass::Test, "cargo test"),
            Some("build" | "check" | "clippy") => scan.add(ShapeClass::Build, "cargo build"),
            Some("install") => scan.add(ShapeClass::PackageInstall, "cargo install"),
            _ => {}
        },
        "npm" | "pnpm" | "yarn" | "bun" => match sub {
            Some("publish") if !has("--dry-run") => {
                scan.add(ShapeClass::Publish, format!("{prog} publish"));
            }
            Some("install" | "i" | "add" | "ci") => {
                scan.add(ShapeClass::PackageInstall, format!("{prog} install"));
            }
            Some("test" | "t") => scan.add(ShapeClass::Test, format!("{prog} test")),
            Some("run") => match args.iter().filter(|a| !a.starts_with('-')).nth(1) {
                Some(s) if s == "build" => scan.add(ShapeClass::Build, format!("{prog} run build")),
                Some(s) if s == "test" => scan.add(ShapeClass::Test, format!("{prog} run test")),
                _ => {}
            },
            _ => {}
        },
        "gem" if sub == Some("push") => scan.add(ShapeClass::Publish, "gem push"),
        "docker" | "podman"
            if sub == Some("push")
                || (sub == Some("image")
                    && args
                        .iter()
                        .filter(|a| !a.starts_with('-'))
                        .nth(1)
                        .is_some_and(|a| a == "push")) =>
        {
            scan.add(ShapeClass::Publish, format!("{prog} push"));
        }
        "gh" if sub == Some("release")
            && args
                .iter()
                .filter(|a| !a.starts_with('-'))
                .nth(1)
                .is_some_and(|a| a == "create" || a == "upload" || a == "delete") =>
        {
            scan.add(ShapeClass::Publish, "gh release");
        }
        "twine" if sub == Some("upload") => scan.add(ShapeClass::Publish, "twine upload"),
        "pip" | "pip3" if sub == Some("upload") => {
            scan.add(ShapeClass::Publish, format!("{prog} upload"));
        }
        "python" | "python3"
            if args
                .windows(3)
                .any(|w| w[0] == "-m" && w[1] == "twine" && w[2] == "upload") =>
        {
            scan.add(ShapeClass::Publish, "twine upload");
        }
        "pip" | "pip3" | "brew" | "gem" | "apt" | "apt-get" | "uv"
            if has("install") || sub == Some("add") =>
        {
            scan.add(ShapeClass::PackageInstall, format!("{prog} install"));
        }
        "go" => match sub {
            Some("test") => scan.add(ShapeClass::Test, "go test"),
            Some("build") => scan.add(ShapeClass::Build, "go build"),
            Some("install" | "get") => scan.add(ShapeClass::PackageInstall, "go install"),
            _ => {}
        },
        "python" | "python3" if args.windows(2).any(|w| w[0] == "-m" && w[1] == "pytest") => {
            scan.add(ShapeClass::Test, "pytest");
        }
        "make" | "cmake" | "ninja" => scan.add(ShapeClass::Build, prog),
        "export" | "declare" | "typeset" if args.iter().any(|a| git_config_var(a)) => {
            scan.add(ShapeClass::GitConfig, "GIT_CONFIG_*");
        }
        "tee" => {
            for a in args.iter().filter(|a| !a.starts_with('-')) {
                scan.note_temp(a);
                if scan.outside(a) {
                    let t = scan.write_target(a);
                    scan.add_targets(
                        ShapeClass::WriteOutsideWorkspace,
                        format!("tee {a}"),
                        vec![t],
                    );
                }
            }
        }
        "find" => {
            if has("-delete") {
                scan.add(ShapeClass::Delete, "find -delete");
                scan.add(ShapeClass::ForceDelete, "find -delete");
            }
            let mut i = 0;
            while i < args.len() {
                if matches!(args[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    let inner: Vec<String> = args[i + 1..]
                        .iter()
                        .take_while(|a| *a != ";" && *a != "+")
                        .cloned()
                        .collect();
                    i += inner.len() + 1;
                    if depth < MAX_DEPTH && !inner.is_empty() {
                        let sub = Segment {
                            words: inner,
                            ..Segment::default()
                        };
                        let outer = std::mem::replace(&mut scan.per_found, true);
                        classify(&sub, false, scan, depth + 1);
                        scan.per_found = outer;
                        scan.touched = true;
                    }
                }
                i += 1;
            }
            if !scan.touched {
                scan.add(ShapeClass::Read, "find");
            }
        }
        p if FORMATTERS.contains(&p) => scan.add(ShapeClass::Formatter, p),
        p if TESTERS.contains(&p) => scan.add(ShapeClass::Test, p),
        p if READS.contains(&p) => scan.add(ShapeClass::Read, p),
        _ => {}
    }
    if !scan.touched {
        scan.add(ShapeClass::Unknown, prog);
    }
}

/// Scans one command line, then every substitution found in it.
fn scan_line(scan: &mut Scan, command: &str, depth: usize) {
    if depth > MAX_DEPTH {
        scan.add(ShapeClass::Unknown, "nested too deep");
        return;
    }
    let (segs, subs) = segments(command);
    for (i, seg) in segs.iter().enumerate() {
        let next_shell = segs.get(i + 1).is_some_and(|n| {
            n.piped
                && n.words
                    .iter()
                    .find(|w| !w.contains('=') && !matches!(program(w), "sudo" | "env"))
                    .is_some_and(|w| SHELLS.contains(&program(w)))
        });
        classify(seg, next_shell, scan, depth);
    }
    for sub in subs {
        scan_line(scan, &sub, depth + 1);
    }
}

impl Shape {
    /// Shape of a command with no workspace context: any absolute path or a
    /// `..` escape counts as outside the workspace.
    pub fn of(command: &str) -> Shape {
        Self::scan(command, None, None)
    }

    /// Shape of a command run in `cwd` inside `workspace`.
    pub fn of_in(command: &str, workspace: &Path, cwd: &Path) -> Shape {
        Self::scan(command, Some((workspace, cwd)), None)
    }

    /// [`Shape::of_in`] knowing the files this session wrote in the temp
    /// folder: a plain delete of only those is read as no delete.
    pub fn of_session(
        command: &str,
        workspace: &Path,
        cwd: &Path,
        temp_written: &std::collections::HashSet<PathBuf>,
    ) -> Shape {
        Self::scan(command, Some((workspace, cwd)), Some(temp_written))
    }

    fn scan(
        command: &str,
        ctx: Option<(&Path, &Path)>,
        temp_written: Option<&std::collections::HashSet<PathBuf>>,
    ) -> Shape {
        let mut scan = Scan {
            classes: Vec::new(),
            hits: Vec::new(),
            touched: false,
            ctx,
            targets: Vec::new(),
            dir_moved: moves_dir(command),
            remote_moved: rewrites_remote(command),
            links: makes_link(command),
            writers: 0,
            other_writers: false,
            temp_written,
            temp_writes: Vec::new(),
            per_found: false,
        };
        // A first pass counts the segments that can write files.
        let mut probe = Scan {
            classes: Vec::new(),
            hits: Vec::new(),
            touched: false,
            ctx: None,
            targets: Vec::new(),
            dir_moved: false,
            remote_moved: false,
            links: false,
            writers: 0,
            other_writers: false,
            temp_written: None,
            temp_writes: Vec::new(),
            per_found: false,
        };
        scan_line(&mut probe, command, 0);
        scan.other_writers = probe.writers > 0;
        scan_line(&mut scan, command, 0);
        // A substitution never leaves a line looking like a plain read.
        if (command.contains("$(") || command.contains('`'))
            && scan.classes.iter().all(|c| *c == ShapeClass::Read)
        {
            scan.add(ShapeClass::Unknown, "substitution");
        }
        if scan.classes.is_empty() {
            scan.classes.push(ShapeClass::Unknown);
        }
        let summary = if scan.hits.is_empty() {
            let labels: Vec<String> = scan
                .classes
                .iter()
                .map(|c| c.label().to_lowercase())
                .collect();
            labels.join(", ")
        } else {
            // Group evidence: "rm -rf (Delete, ForceDelete)".
            let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
            for (ev, class) in &scan.hits {
                match groups.iter_mut().find(|(e, _)| e == ev) {
                    Some((_, cs)) => {
                        if !cs.contains(&class.label()) {
                            cs.push(class.label());
                        }
                    }
                    None => groups.push((ev.clone(), vec![class.label()])),
                }
            }
            let parts: Vec<String> = groups
                .iter()
                .map(|(e, cs)| format!("{e} ({})", cs.join(", ")))
                .collect();
            format!("destructive: {}", parts.join("; "))
        };
        Shape {
            classes: scan.classes,
            summary,
            targets: scan.targets,
            temp_writes: scan.temp_writes,
        }
    }

    /// The targets the call has for one class.
    pub fn targets_of(&self, class: ShapeClass) -> Vec<&str> {
        self.targets
            .iter()
            .filter(|t| t.class == class)
            .map(|t| t.text.as_str())
            .collect()
    }

    pub fn is_destructive(&self) -> bool {
        self.classes.iter().any(|c| c.is_destructive())
    }

    pub fn destructive(&self) -> Vec<ShapeClass> {
        self.classes
            .iter()
            .copied()
            .filter(|c| c.is_destructive())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Unix paths: on Windows none of these is absolute.
    #[cfg(unix)]
    #[test]
    fn a_temp_folder_given_as_home_root_or_the_workspace_is_never_one() {
        let home = Path::new("/srv/u");
        let ws = Path::new("/srv/u/ws");
        for tmp in [
            "/srv/u",
            "/",
            "/srv",
            "/srv/u/ws/tmp-but-inside",
            "/srv/u/cache",
        ] {
            let roots = temp_roots(Path::new(tmp), Some(home), Some(ws));
            assert!(!roots.contains(&PathBuf::from(tmp)), "{tmp}: {roots:?}");
        }
        // A folder of its own beside them counts; /tmp always does.
        let roots = temp_roots(Path::new("/scratch/t"), Some(home), Some(ws));
        assert!(roots.contains(&PathBuf::from("/scratch/t")));
        assert!(roots.contains(&PathBuf::from("/tmp")));
        // A system temp location counts even when it holds the workspace.
        let roots = temp_roots(
            Path::new("/var/folders/x/T"),
            Some(home),
            Some(Path::new("/var/folders/x/T/ws")),
        );
        assert!(roots.contains(&PathBuf::from("/var/folders/x/T")));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_temp_folder_given_as_home_a_drive_or_the_workspace_is_never_one() {
        let home = Path::new(r"C:\Users\u");
        let ws = Path::new(r"C:\Users\u\ws");
        for tmp in [r"C:\Users\u", r"C:\", r"C:\Users", r"C:\Users\u\ws\t"] {
            let roots = temp_roots(Path::new(tmp), Some(home), Some(ws));
            assert!(!roots.contains(&PathBuf::from(tmp)), "{tmp}: {roots:?}");
        }
        let roots = temp_roots(Path::new(r"D:\scratch\t"), Some(home), Some(ws));
        assert!(roots.contains(&PathBuf::from(r"D:\scratch\t")));
        // `/tmp` has no drive: it never makes a Windows path a temp one.
        assert!(!in_temp(Path::new(r"C:\tmp\x"), Some(ws)));
    }
}
