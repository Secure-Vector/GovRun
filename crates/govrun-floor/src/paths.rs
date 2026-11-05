//! Where a shell path really lands: links followed, `~name` looked up,
//! globs and brace groups expanded. These are the only floor checks that
//! read the disk (and the user database); each is bounded.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use crate::fold::{fold_name, names_match};

/// The most paths one glob or brace target may expand to; more is a
/// target the floor cannot judge.
pub(crate) const MAX_MATCHES: usize = 1_000;
/// The most folder entries one glob may read on the way.
const MAX_SCANNED: usize = 20_000;

/// Bounds shared by everything one shell call expands, across its nested
/// `sh -c` bodies and substitutions: paths from braces and globs, folder
/// reads, and user-database lookups. Past one, the call asks as an
/// opaque command and the expensive work stops.
const BUDGET_PATHS: usize = 5_000;
const BUDGET_READS: usize = 2_000;
const BUDGET_USERS: usize = 64;
/// The most links followed by hand in one path; more is a loop.
const MAX_HOPS: usize = 40;

#[derive(Default)]
struct Budget {
    paths: usize,
    reads: usize,
    users: HashMap<String, Option<PathBuf>>,
    physical: HashMap<(PathBuf, bool), Option<PathBuf>>,
    over: Option<String>,
}

thread_local! {
    static BUDGET: RefCell<Budget> = RefCell::new(Budget::default());
}

/// Starts a new call's budget (and forgets the last call's lookups).
pub(crate) fn reset_budget() {
    BUDGET.with(|b| *b.borrow_mut() = Budget::default());
}

/// Why the call's budget ran out, if it did.
pub(crate) fn budget_over() -> Option<String> {
    BUDGET.with(|b| b.borrow().over.clone())
}

fn overspend(why: &str) {
    BUDGET.with(|b| {
        b.borrow_mut().over.get_or_insert_with(|| why.to_string());
    });
}

/// Takes `n` expanded paths from the budget; `false` once it is spent.
pub(crate) fn spend_paths(n: usize) -> bool {
    let ok = BUDGET.with(|b| {
        let mut b = b.borrow_mut();
        b.paths += n;
        b.over.is_none() && b.paths <= BUDGET_PATHS
    });
    if !ok {
        overspend("expands to more paths than the floor reads in one call");
    }
    ok
}

/// The paths still left in the budget.
pub(crate) fn paths_left() -> usize {
    BUDGET.with(|b| {
        let b = b.borrow();
        if b.over.is_some() {
            0
        } else {
            BUDGET_PATHS.saturating_sub(b.paths)
        }
    })
}

fn spend_read(n: usize) -> bool {
    let ok = BUDGET.with(|b| {
        let mut b = b.borrow_mut();
        b.reads += n;
        b.over.is_none() && b.reads <= BUDGET_READS
    });
    if !ok {
        overspend("reads more folders than the floor reads in one call");
    }
    ok
}

/// `p` (absolute, `..` not yet folded) as the kernel resolves it: every
/// existing component read back with its links followed (a dangling link
/// too, by hand: its target need not exist), `..` taken from the folder
/// reached so far, the missing rest appended as written. With
/// `follow_last` false the last component is not followed (`rm link`
/// removes the link, not what it points to). On macOS a path on the data
/// volume (`/System/Volumes/Data/...`) comes back as the `/...` path it
/// is. `None` for a loop of links.
pub(crate) fn physical_checked(p: &Path, follow_last: bool) -> Option<PathBuf> {
    let key = (p.to_path_buf(), follow_last);
    if let Some(hit) = BUDGET.with(|b| b.borrow().physical.get(&key).cloned()) {
        return hit;
    }
    let out = walk(p, follow_last).map(|x| data_volume_path(&x));
    BUDGET.with(|b| b.borrow_mut().physical.insert(key, out.clone()));
    out
}

/// [`physical_checked`], with a loop of links left as written.
pub(crate) fn physical(p: &Path, follow_last: bool) -> PathBuf {
    physical_checked(p, follow_last).unwrap_or_else(|| data_volume_path(p))
}

/// On macOS the user's data volume is also reached as
/// `/System/Volumes/Data/...` (a link such as `/home` resolves there): it
/// is the `/...` path.
pub(crate) fn data_volume_path(p: &Path) -> PathBuf {
    const DATA: &str = "/System/Volumes/Data";
    match p.strip_prefix(DATA) {
        Ok(rest) if cfg!(target_os = "macos") => Path::new("/").join(rest),
        _ => p.to_path_buf(),
    }
}

enum Part {
    /// A prefix or the root: starts over from there.
    Root(OsString),
    Up,
    Name(OsString),
}

fn parts(p: &Path) -> Vec<Part> {
    p.components()
        .filter_map(|c| match c {
            Component::Prefix(_) | Component::RootDir => Some(Part::Root(c.as_os_str().into())),
            Component::CurDir => None,
            Component::ParentDir => Some(Part::Up),
            Component::Normal(n) => Some(Part::Name(n.into())),
        })
        .collect()
}

fn walk(p: &Path, follow_last: bool) -> Option<PathBuf> {
    let mut todo: VecDeque<Part> = parts(p).into();
    let mut cur = PathBuf::new();
    // Whether `cur` exists and is already canonical.
    let mut real = true;
    let mut hops = 0usize;
    while let Some(part) = todo.pop_front() {
        match part {
            Part::Root(r) => {
                cur.push(r);
                real = true;
                if let Ok(canon) = std::fs::canonicalize(&cur) {
                    cur = canon;
                }
            }
            Part::Up => {
                cur.pop();
            }
            Part::Name(name) => {
                let next = cur.join(&name);
                let last = !todo.iter().any(|x| matches!(x, Part::Name(_)));
                if !(real && (follow_last || !last)) {
                    real = false;
                    cur = next;
                    continue;
                }
                if let Ok(canon) = std::fs::canonicalize(&next) {
                    cur = canon;
                    continue;
                }
                let link =
                    std::fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink());
                if !link {
                    real = false;
                    cur = next;
                    continue;
                }
                // A dangling link, or a loop: follow its text by hand,
                // a relative target from the link's own folder (`cur`).
                hops += 1;
                if hops > MAX_HOPS {
                    return None;
                }
                let target = std::fs::read_link(&next).ok()?;
                for t in parts(&target).into_iter().rev() {
                    todo.push_front(t);
                }
            }
        }
    }
    Some(cur)
}

/// The home folder of the user `name`, from the user database; `None`
/// for an unknown name (the shell then leaves `~name` as written).
pub(crate) fn user_home(name: &str) -> Option<PathBuf> {
    if let Some(hit) = BUDGET.with(|b| b.borrow().users.get(name).cloned()) {
        return hit;
    }
    let full = BUDGET.with(|b| b.borrow().users.len() >= BUDGET_USERS);
    if full {
        overspend("looks up more user names than the floor reads in one call");
        return None;
    }
    let found = lookup_user(name);
    BUDGET.with(|b| b.borrow_mut().users.insert(name.to_string(), found.clone()));
    found
}

#[cfg(unix)]
fn lookup_user(name: &str) -> Option<PathBuf> {
    use std::ffi::{CStr, CString, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let cname = CString::new(name).ok()?;
    for size in [16 * 1024usize, 256 * 1024] {
        let mut buf: Vec<libc::c_char> = vec![0; size];
        // SAFETY: `passwd` is plain data; zeroed is a valid value that
        // getpwnam_r overwrites.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call and `buf.len()` is
        // the buffer's real length.
        let rc = unsafe {
            libc::getpwnam_r(
                cname.as_ptr(),
                &mut pwd,
                buf.as_mut_ptr(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE {
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: getpwnam_r succeeded, so `pw_dir` points at a
        // NUL-terminated string inside `buf`, alive here.
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
        let dir = OsStr::from_bytes(dir.to_bytes());
        return (!dir.is_empty()).then(|| PathBuf::from(dir));
    }
    None
}

#[cfg(not(unix))]
fn lookup_user(_: &str) -> Option<PathBuf> {
    None
}

/// A word the shell would glob: an unescaped `*`, `?` or a `[...]` class.
pub(crate) fn has_glob(w: &str) -> bool {
    w.contains(['*', '?']) || w.find('[').is_some_and(|i| w[i + 1..].contains(']'))
}

/// `name` matches the shell pattern `pat`: `*`, `?`, `[abc]`, `[a-z]`,
/// `[!x]` / `[^x]`. A name starting with a dot only matches a pattern
/// that starts with one, as the shell globs. `fold` compares the way a
/// folding file system does ([`fold_name`]: case and normalisation).
pub(crate) fn glob_match(pat: &str, name: &str, fold: bool) -> bool {
    if name.starts_with('.') && !pat.starts_with('.') {
        return false;
    }
    let (p, n): (Vec<char>, Vec<char>) = if fold {
        (
            fold_name(pat).chars().collect(),
            fold_name(name).chars().collect(),
        )
    } else {
        (pat.chars().collect(), name.chars().collect())
    };
    let (mut pi, mut ni) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        let step = match p.get(pi) {
            Some('*') => {
                star = Some((pi, ni));
                pi += 1;
                continue;
            }
            Some('?') => Some(1),
            Some('[') => class_match(&p[pi..], n[ni]),
            Some(&c) => (c == n[ni]).then_some(1),
            None => None,
        };
        match step {
            Some(len) => {
                pi += len;
                ni += 1;
            }
            None => match star {
                Some((sp, sn)) => {
                    pi = sp + 1;
                    ni = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// `[...]` at the start of `p` against `c`: the class's length when `c`
/// is in it, `None` when not. An unclosed `[` is a literal `[`.
fn class_match(p: &[char], c: char) -> Option<usize> {
    let Some(close) = p.iter().skip(2).position(|&x| x == ']').map(|i| i + 2) else {
        return (c == '[').then_some(1);
    };
    let body = &p[1..close];
    let (neg, body) = match body.first() {
        Some('!' | '^') => (true, &body[1..]),
        _ => (false, body),
    };
    let mut hit = false;
    let mut i = 0;
    while i < body.len() {
        if body.get(i + 1) == Some(&'-') && i + 2 < body.len() {
            hit |= (body[i]..=body[i + 2]).contains(&c);
            i += 3;
        } else {
            hit |= body[i] == c;
            i += 1;
        }
    }
    (hit != neg).then_some(close + 1)
}

/// `w` with its brace groups expanded as bash does (`a{b,c}` and
/// `{1..3}`, `{a..e}`), outermost first; `${NAME}` is left alone. `None`
/// when it expands past [`MAX_MATCHES`] words or what is left of the
/// call's budget; the words it makes are taken from that budget.
pub(crate) fn brace_expand(w: &str) -> Option<Vec<String>> {
    let cap = MAX_MATCHES.min(paths_left());
    let out = brace_words(w, cap)?;
    spend_paths(out.len()).then_some(out)
}

fn brace_words(w: &str, cap: usize) -> Option<Vec<String>> {
    let mut done = Vec::new();
    let mut todo = vec![w.to_string()];
    while let Some(word) = todo.pop() {
        match first_group(&word)? {
            None => done.push(word),
            Some((open, close, alts)) => {
                for a in alts {
                    todo.push(format!("{}{a}{}", &word[..open], &word[close + 1..]));
                }
            }
        }
        if done.len() + todo.len() > cap {
            overspend("expands to more paths than the floor reads in one call");
            return None;
        }
    }
    done.reverse();
    Some(done)
}

/// The first brace group in `w` that expands: its `{`, its `}` and the
/// words it stands for. `None` (outer) for a sequence too long to expand.
type Group = (usize, usize, Vec<String>);
fn first_group(w: &str) -> Option<Option<Group>> {
    let b = w.as_bytes();
    let mut from = 0;
    while let Some(rel) = w[from..].find('{') {
        let open = from + rel;
        from = open + 1;
        if open > 0 && b[open - 1] == b'$' {
            continue;
        }
        // The matching `}` and the top-level commas.
        let mut depth = 0usize;
        let mut commas = Vec::new();
        let mut close = None;
        for (i, &c) in b.iter().enumerate().skip(open + 1) {
            match c {
                b'{' => depth += 1,
                b'}' if depth == 0 => {
                    close = Some(i);
                    break;
                }
                b'}' => depth -= 1,
                b',' if depth == 0 => commas.push(i),
                _ => {}
            }
        }
        let Some(close) = close else { continue };
        if !commas.is_empty() {
            let mut alts = Vec::new();
            let mut start = open + 1;
            for c in commas.into_iter().chain([close]) {
                alts.push(w[start..c].to_string());
                start = c + 1;
            }
            return Some(Some((open, close, alts)));
        }
        match sequence(&w[open + 1..close]) {
            Some(Some(alts)) => return Some(Some((open, close, alts))),
            Some(None) => return None,
            None => {}
        }
    }
    Some(None)
}

/// `1..3`, `3..1`, `1..9..2`, `a..e`: the words of a brace sequence;
/// `Some(None)` when it has more than [`MAX_MATCHES`].
fn sequence(body: &str) -> Option<Option<Vec<String>>> {
    let parts: Vec<&str> = body.split("..").collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let step: i128 = match parts.get(2) {
        Some(s) => i128::from(s.parse::<i64>().ok()?).abs().max(1),
        None => 1,
    };
    let (a, z) = (parts[0], parts[1]);
    let range = |from: i128, to: i128| -> Option<Vec<i128>> {
        let count = (from - to).abs() / step + 1;
        if count > MAX_MATCHES as i128 {
            return None;
        }
        let dir = if to >= from { step } else { -step };
        Some((0..count).map(|k| from + k * dir).collect())
    };
    if let (Ok(x), Ok(y)) = (a.parse::<i64>(), z.parse::<i64>()) {
        return Some(
            range(x.into(), y.into()).map(|r| r.into_iter().map(|v| v.to_string()).collect()),
        );
    }
    let one = |s: &str| {
        let mut c = s.chars();
        match (c.next(), c.next()) {
            (Some(ch), None) if ch.is_ascii_alphabetic() => Some(i128::from(ch as u32)),
            _ => None,
        }
    };
    let (x, y) = (one(a)?, one(z)?);
    Some(range(x, y).map(|r| {
        r.into_iter()
            .filter_map(|v| {
                u32::try_from(v)
                    .ok()
                    .and_then(char::from_u32)
                    .map(String::from)
            })
            .collect()
    }))
}

/// The paths the absolute glob `p` matches, read from the disk (a
/// literal part after the last pattern need not exist yet).
/// `None` when it would match more than [`MAX_MATCHES`] or read more than
/// [`MAX_SCANNED`] entries: the floor cannot judge it.
pub(crate) fn glob_paths(p: &Path) -> Option<Vec<PathBuf>> {
    let mut cur: Vec<PathBuf> = vec![PathBuf::new()];
    let mut scanned = 0usize;
    for c in p.components() {
        let Component::Normal(name) = c else {
            for x in cur.iter_mut() {
                x.push(c.as_os_str());
            }
            continue;
        };
        let name = name.to_string_lossy();
        if !has_glob(&name) {
            for x in cur.iter_mut() {
                x.push(name.as_ref());
            }
            continue;
        }
        let mut next = Vec::new();
        for dir in &cur {
            if !spend_read(1) {
                return None;
            }
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for e in entries.flatten() {
                scanned += 1;
                // Every thousand entries listed costs one more read.
                if scanned > MAX_SCANNED || (scanned % 1000 == 0 && !spend_read(1)) {
                    return None;
                }
                let n = e.file_name();
                if glob_match(&name, &n.to_string_lossy(), false) {
                    next.push(dir.join(n));
                    if next.len() > MAX_MATCHES {
                        return None;
                    }
                }
            }
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    spend_paths(cur.len()).then_some(cur)
}

/// The protected paths the absolute glob `p` could name although they may
/// not exist yet: each of `protected` the pattern's leading components
/// match (with the rest of the pattern appended), and the pattern with a
/// component standing for `.govrun`, or a pair standing for `.git/hooks`,
/// written out.
pub(crate) fn pattern_hits(p: &Path, protected: &[PathBuf]) -> Vec<PathBuf> {
    // Folded on every platform: these are protected names (on Linux a
    // Unicode spelling is another folder, so a hit there is an extra Ask).
    let comps: Vec<String> = p
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let same = |pat: &str, name: &str| {
        if has_glob(pat) {
            glob_match(pat, name, true)
        } else {
            names_match(pat, name)
        }
    };
    let mut out = Vec::new();
    for q in protected {
        let qs: Vec<String> = q
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if qs.len() <= comps.len() && qs.iter().zip(&comps).all(|(name, pat)| same(pat, name)) {
            let mut hit = q.clone();
            hit.extend(&comps[qs.len()..]);
            out.push(hit);
        }
    }
    for (i, pat) in comps.iter().enumerate() {
        if !has_glob(pat) {
            continue;
        }
        let with = |at: usize, names: &[&str]| -> PathBuf {
            let mut c = comps.clone();
            for (k, n) in names.iter().enumerate() {
                c[at + k] = n.to_string();
            }
            c.iter().collect()
        };
        if same(pat, ".govrun") {
            out.push(with(i, &[".govrun"]));
        }
        if let Some(next) = comps.get(i + 1)
            && same(pat, ".git")
            && same(next, "hooks")
        {
            out.push(with(i, &[".git", "hooks"]));
        }
        if i > 0 && same(&comps[i - 1], ".git") && same(pat, "hooks") {
            out.push(with(i - 1, &[".git", "hooks"]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_as_the_shell_does() {
        for (p, n) in [
            ("*.rs", "a.rs"),
            (".gov*", ".govrun"),
            (".g?vrun", ".govrun"),
            (".[g]ovrun", ".govrun"),
            ("[!x]b", "ab"),
            ("a[a-c]", "ab"),
            ("*", "x"),
            (".*", ".git"),
        ] {
            assert!(glob_match(p, n, false), "{p} {n}");
        }
        for (p, n) in [
            ("*", ".govrun"),
            ("?govrun", ".govrun"),
            ("*.rs", "a.rb"),
            ("[!a]b", "ab"),
        ] {
            assert!(!glob_match(p, n, false), "{p} {n}");
        }
    }

    #[test]
    fn braces_expand_as_bash_does() {
        assert_eq!(brace_expand("a{b,c}d").unwrap(), ["abd", "acd"]);
        assert_eq!(brace_expand(".g{o..o}v").unwrap(), [".gov"]);
        assert_eq!(brace_expand("x{1..3}").unwrap(), ["x1", "x2", "x3"]);
        assert_eq!(brace_expand("${HOME}/a").unwrap(), ["${HOME}/a"]);
        assert_eq!(brace_expand("{a}").unwrap(), ["{a}"]);
        assert!(brace_expand("{1..100000}").is_none());
        assert!(brace_expand("{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}").is_none());
    }
}
