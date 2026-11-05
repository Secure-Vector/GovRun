//! The git state of each workspace an agent runs in, for the pane foot and
//! the rail's workspace headings: branch, dirty tree, ahead and behind.
//!
//! `git status --porcelain=v2 --branch` runs on a helper thread when a
//! workspace is first watched and every [`GIT_EVERY`] after; the view only
//! ever reads the cache, so a slow repository never blocks a frame.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::owned::lock;

/// How often a watched workspace's git state is read again.
pub const GIT_EVERY: Duration = Duration::from_secs(10);

/// What `git status` says about a workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitState {
    /// The checked-out branch, or the short commit when detached.
    pub branch: Option<String>,
    /// The working tree has changes (staged, unstaged, untracked or
    /// unmerged).
    pub dirty: bool,
    /// Commits ahead of and behind the upstream; `None` without one.
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    /// The checkout is a linked worktree (`git worktree add`), not the
    /// repository's main working tree.
    pub worktree: bool,
}

/// True for the text of a `.git` *file* that makes its folder a linked
/// worktree: `gitdir: <repo>/.git/worktrees/<name>`, the gitdir's last
/// three parts being `.git`, `worktrees` and one name. A submodule's
/// `.git` file points under `modules/` instead, and a repository that
/// merely sits under a folder named `worktrees` is not one either.
pub fn parse_dot_git_file(text: &str) -> bool {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))
        .is_some_and(|dir| {
            let dir = dir.trim().replace('\\', "/");
            let parts: Vec<&str> = dir
                .trim_end_matches('/')
                .split('/')
                .filter(|p| !p.is_empty())
                .collect();
            matches!(
                parts.as_slice(),
                [.., dot_git, "worktrees", name]
                    if *dot_git == ".git" && !name.is_empty()
            )
        })
}

/// True when `dir` sits in a linked worktree: the nearest `.git` above it
/// (itself included) is a small file whose `gitdir:` points into a
/// repository's `worktrees/`. Reads the filesystem only; runs nothing.
pub fn linked_worktree(dir: &Path) -> bool {
    for d in dir.ancestors() {
        let dot_git = d.join(".git");
        match std::fs::symlink_metadata(&dot_git) {
            Ok(m) if m.is_dir() => return false,
            // A symlinked `.git` ends the walk: it is this folder's, and
            // never read through (nor an ancestor's asked instead).
            Ok(m) if m.file_type().is_symlink() => return false,
            Ok(m) if m.is_file() => {
                return m.len() <= 4096
                    && std::fs::read_to_string(&dot_git).is_ok_and(|t| parse_dot_git_file(&t));
            }
            _ => {}
        }
    }
    false
}

/// Parses `git status --porcelain=v2 --branch` output.
pub fn parse_porcelain_v2(text: &str) -> GitState {
    let mut g = GitState::default();
    let mut oid: Option<String> = None;
    let mut detached = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            if rest == "(detached)" {
                detached = true;
            } else {
                g.branch = Some(rest.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.oid ") {
            if rest != "(initial)" {
                oid = Some(rest.chars().take(8).collect());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            let mut parts = rest.split_whitespace();
            g.ahead = parts
                .next()
                .and_then(|a| a.strip_prefix('+'))
                .and_then(|a| a.parse().ok());
            g.behind = parts
                .next()
                .and_then(|b| b.strip_prefix('-'))
                .and_then(|b| b.parse().ok());
        } else if line.starts_with("1 ")
            || line.starts_with("2 ")
            || line.starts_with("u ")
            || line.starts_with("? ")
        {
            g.dirty = true;
        }
    }
    if detached {
        g.branch = oid;
    }
    g
}

/// The git part of a workspace label: `main`, `main*` when dirty, then
/// `↑n` and `↓m` for commits ahead and behind the upstream (each only when
/// not zero). `None` when the workspace is not a repository.
pub fn git_text(g: &GitState) -> Option<String> {
    let branch = g.branch.as_deref()?;
    let mut s = govrun_tui::sanitize(branch);
    if g.dirty {
        s.push('*');
    }
    let mut ab = Vec::new();
    if let Some(a) = g.ahead.filter(|&a| a > 0) {
        ab.push(format!("↑{a}"));
    }
    if let Some(b) = g.behind.filter(|&b| b > 0) {
        ab.push(format!("↓{b}"));
    }
    if !ab.is_empty() {
        s.push(' ');
        s.push_str(&ab.join(" "));
    }
    if g.worktree {
        s.push_str(WORKTREE_MARK);
    }
    Some(s)
}

/// What [`git_text`] appends for a linked worktree.
pub const WORKTREE_MARK: &str = " · worktree";

/// [`git_text`] shortened `level` steps, for a foot with less room: 0 the
/// whole text, 1 without ahead and behind, 2 the branch alone (no dirty
/// mark, no worktree mark). Works on the text, so it also shortens a
/// branch read from `.git/HEAD`.
pub fn git_text_at(text: &str, level: u8) -> String {
    let (head, worktree) = match text.strip_suffix(WORKTREE_MARK) {
        Some(h) => (h, true),
        None => (text, false),
    };
    // A branch name has no spaces: the first word is the branch and its
    // dirty mark, the rest the ahead and behind.
    let branch = head.split(' ').next().unwrap_or(head);
    match level {
        0 => text.to_string(),
        1 if worktree => format!("{branch}{WORKTREE_MARK}"),
        1 => branch.to_string(),
        _ => branch.trim_end_matches('*').to_string(),
    }
}

/// The workspace segment of a pane foot: `<basename> · <branch><*> <↑n
/// ↓m>`, or the basename alone outside a repository.
#[cfg_attr(not(test), allow(dead_code))]
pub fn workspace_segment(base: &str, g: Option<&GitState>) -> String {
    match g.and_then(git_text) {
        Some(t) => format!("{} · {t}", govrun_tui::sanitize(base)),
        None => govrun_tui::sanitize(base),
    }
}

/// Reads a workspace's git status; `None` when it is not a repository or
/// git is missing.
pub trait GitProbe: Send + 'static {
    fn status(&self, dir: &Path) -> Option<String>;

    /// True when `dir` is in a linked worktree; read after a status that
    /// found a repository.
    fn worktree(&self, _dir: &Path) -> bool {
        false
    }
}

/// The real probe: runs `git status --porcelain=v2 --branch` directly (no
/// shell), without optional locks, and with the fsmonitor hook off so a
/// repository's own config cannot run a command.
pub struct SystemGit;

impl GitProbe for SystemGit {
    fn status(&self, dir: &Path) -> Option<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "core.fsmonitor=false",
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "--branch",
            ])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// No extra command: the nearest `.git` file says it.
    fn worktree(&self, dir: &Path) -> bool {
        linked_worktree(dir)
    }
}

type Cache = Arc<Mutex<HashMap<PathBuf, Option<GitState>>>>;

/// The git states of the watched workspaces, refreshed on a helper thread.
pub struct GitWatch {
    cache: Cache,
    watched: Arc<Mutex<HashSet<PathBuf>>>,
    tx: Option<Sender<PathBuf>>,
}

impl GitWatch {
    /// Starts the helper thread with `probe`; `dirty` is set whenever a
    /// state changes, so the view redraws.
    pub fn start(probe: impl GitProbe, dirty: Arc<AtomicBool>) -> GitWatch {
        let cache: Cache = Arc::new(Mutex::new(HashMap::new()));
        let watched = Arc::new(Mutex::new(HashSet::new()));
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let (c, w) = (cache.clone(), watched.clone());
        let spawned = std::thread::Builder::new()
            .name("govrun-git".into())
            .spawn(move || {
                let refresh = |dir: &Path| {
                    let state = probe.status(dir).map(|t| GitState {
                        worktree: probe.worktree(dir),
                        ..parse_porcelain_v2(&t)
                    });
                    let mut cache = lock(&c);
                    if cache.get(dir) != Some(&state) {
                        cache.insert(dir.to_path_buf(), state);
                        dirty.store(true, Ordering::Release);
                    }
                };
                loop {
                    match rx.recv_timeout(GIT_EVERY) {
                        Ok(dir) => refresh(&dir),
                        Err(RecvTimeoutError::Timeout) => {
                            let dirs: Vec<PathBuf> = lock(&w).iter().cloned().collect();
                            for d in dirs {
                                refresh(&d);
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        GitWatch {
            cache,
            watched,
            tx: spawned.ok().map(|_| tx),
        }
    }

    /// Watches exactly `dirs` from now on: a new one is read at once, the
    /// others on the timer; one no longer listed is not read again.
    pub fn watch(&self, dirs: impl IntoIterator<Item = PathBuf>) {
        let want: HashSet<PathBuf> = dirs.into_iter().filter(|d| d.is_absolute()).collect();
        let mut watched = lock(&self.watched);
        if let Some(tx) = &self.tx {
            for d in want.difference(&watched) {
                let _ = tx.send(d.clone());
            }
        }
        *watched = want;
    }

    /// The last state read for `dir`: `Some(None)` when it is not a
    /// repository, `None` while it was never read.
    pub fn get(&self, dir: &Path) -> Option<Option<GitState>> {
        lock(&self.cache).get(dir).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_v2_gives_branch_dirty_and_ahead_behind() {
        let clean = "# branch.oid 0123456789abcdef\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +0 -0\n";
        let g = parse_porcelain_v2(clean);
        assert_eq!(g.branch.as_deref(), Some("main"));
        assert!(!g.dirty);
        assert_eq!((g.ahead, g.behind), (Some(0), Some(0)));
        assert_eq!(git_text(&g).as_deref(), Some("main"));

        let busy = "# branch.oid 0123456789abcdef\n# branch.head feat/217\n# branch.upstream origin/feat/217\n# branch.ab +2 -1\n1 .M N... 100644 100644 100644 a b src/x.rs\n? notes.txt\n";
        let g = parse_porcelain_v2(busy);
        assert!(g.dirty);
        assert_eq!(git_text(&g).as_deref(), Some("feat/217* ↑2 ↓1"));
        assert_eq!(
            workspace_segment("govrun", Some(&g)),
            "govrun · feat/217* ↑2 ↓1"
        );

        let no_upstream = "# branch.oid 0123456789abcdef\n# branch.head wip\n? a\n";
        let g = parse_porcelain_v2(no_upstream);
        assert_eq!((g.ahead, g.behind), (None, None));
        assert_eq!(git_text(&g).as_deref(), Some("wip*"));

        let ahead_only = "# branch.head main\n# branch.ab +3 -0\n";
        assert_eq!(
            git_text(&parse_porcelain_v2(ahead_only)).as_deref(),
            Some("main ↑3")
        );

        let detached = "# branch.oid 89abcdef01234567\n# branch.head (detached)\n";
        assert_eq!(
            parse_porcelain_v2(detached).branch.as_deref(),
            Some("89abcdef")
        );
        assert_eq!(workspace_segment("shop", None), "shop", "not a repo");
        assert_eq!(
            workspace_segment("shop", Some(&GitState::default())),
            "shop",
            "no branch: the basename alone"
        );
    }

    struct Fake(Arc<Mutex<u32>>);
    impl GitProbe for Fake {
        fn status(&self, dir: &Path) -> Option<String> {
            *lock(&self.0) += 1;
            dir.ends_with("repo")
                .then(|| "# branch.head main\n1 .M x\n".to_string())
        }
    }

    #[test]
    fn a_watched_workspace_is_read_off_the_render_path() {
        let calls = Arc::new(Mutex::new(0));
        let dirty = Arc::new(AtomicBool::new(false));
        let w = GitWatch::start(Fake(calls.clone()), dirty.clone());
        // Absolute on this platform: Windows needs a drive.
        let root = if cfg!(windows) { "C:/w" } else { "/w" };
        let repo = PathBuf::from(format!("{root}/repo"));
        let plain = PathBuf::from(format!("{root}/plain"));
        assert_eq!(w.get(&repo), None, "never read yet");
        w.watch([repo.clone(), plain.clone(), PathBuf::from("relative")]);
        let t0 = std::time::Instant::now();
        while (w.get(&repo).is_none() || w.get(&plain).is_none())
            && t0.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let g = w.get(&repo).flatten().expect("read");
        assert_eq!(git_text(&g).as_deref(), Some("main*"));
        assert_eq!(w.get(&plain), Some(None), "not a repository");
        assert!(dirty.load(Ordering::Acquire));
        assert_eq!(*lock(&calls), 2, "a relative path is never probed");
        // Watching the same set again reads nothing new until the timer.
        w.watch([repo.clone(), plain]);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*lock(&calls), 2);
    }

    #[test]
    fn a_linked_worktree_is_marked_and_a_submodule_is_not() {
        assert!(parse_dot_git_file(
            "gitdir: /Users/me/govrun/.git/worktrees/govrun--217\n"
        ));
        assert!(parse_dot_git_file(
            "gitdir: C:\\\\src\\\\govrun\\\\.git\\\\worktrees\\\\wt\r\n"
        ));
        assert!(!parse_dot_git_file("gitdir: ../.git/modules/vendor/lib\n"));
        assert!(!parse_dot_git_file("not a git file"));
        // A repository under a folder named `worktrees` is not a worktree.
        assert!(!parse_dot_git_file(
            "gitdir: /Users/me/worktrees/repo/.git\n"
        ));
        assert!(!parse_dot_git_file("gitdir: /r/.git/worktrees/\n"));
        let g = GitState {
            worktree: true,
            ..parse_porcelain_v2("# branch.head feat/217\n# branch.ab +2 -1\n? x\n")
        };
        let full = git_text(&g).unwrap();
        assert_eq!(full, "feat/217* ↑2 ↓1 · worktree");
        assert_eq!(git_text_at(&full, 0), full);
        assert_eq!(git_text_at(&full, 1), "feat/217* · worktree");
        assert_eq!(git_text_at(&full, 2), "feat/217");
        assert_eq!(git_text_at("main* ↑1", 1), "main*");
        assert_eq!(git_text_at("main* ↑1", 2), "main");
        assert_eq!(git_text_at("main", 2), "main");
        // Read from the filesystem: a `.git` file into `worktrees/`, found
        // from a folder under it; a `.git` folder is the main tree.
        let d = tempfile::tempdir().unwrap();
        let wt = d.path().join("wt");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /r/.git/worktrees/wt\n").unwrap();
        assert!(linked_worktree(&wt.join("src")));
        let main = d.path().join("main");
        std::fs::create_dir_all(main.join(".git")).unwrap();
        assert!(!linked_worktree(&main));
        // A symlinked `.git` stops the walk before a worktree's file above.
        #[cfg(unix)]
        {
            let inner = wt.join("vendor");
            std::fs::create_dir_all(&inner).unwrap();
            std::os::unix::fs::symlink(main.join(".git"), inner.join(".git")).unwrap();
            assert!(!linked_worktree(&inner));
        }
    }
}
