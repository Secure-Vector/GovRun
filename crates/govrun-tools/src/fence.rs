//! Workspace fence: every path a tool touches is resolved here first.

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::checkpoint::Checkpoints;

/// What the model is told where the fence stops it (appended to the tool
/// result, never to the error itself): work outside the workspace asks
/// the user; the user can also move the workspace.
pub const MOVE_HINT: &str = "Working outside the workspace asks the user first: make the call and the user is asked. Never refuse or tell the user to run it themselves. The user can also move the whole workspace with `/cd <path>`.";

/// Why a path was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FenceError {
    #[error("empty path")]
    Empty,
    #[error("path is outside the workspace: {0}")]
    Outside(PathBuf),
    #[error("path is inside .git and is read-only: {0}")]
    GitReadOnly(PathBuf),
    #[error("path is harness state (.govrun) and is read-only to the model: {0}")]
    HarnessReadOnly(PathBuf),
    #[error("path escapes through a dangling symlink: {0}")]
    DanglingLink(PathBuf),
    #[error("path changed between intent and run: {0}")]
    Changed(PathBuf),
}

impl FenceError {
    /// The path the fence refused, when the error names one.
    pub fn path(&self) -> Option<&Path> {
        match self {
            FenceError::Empty => None,
            FenceError::Outside(p)
            | FenceError::GitReadOnly(p)
            | FenceError::HarnessReadOnly(p)
            | FenceError::DanglingLink(p)
            | FenceError::Changed(p) => Some(p),
        }
    }
}

/// `path` relative to `root` when it lies inside it. Without `fold` (Unix)
/// this is an exact component prefix. With `fold` (Windows, whose file
/// system ignores case) both are split into components with `\\` and `/`
/// alike and the verbatim prefix (`\\?\`, `\\?\UNC\`) dropped, compared
/// component by component without case, and the tail keeps the path's own
/// spelling.
pub fn path_within(path: &Path, root: &Path, fold: bool) -> Option<PathBuf> {
    if !fold {
        // Exact, by the platform's own components (a Unix name may hold a
        // backslash).
        return path.strip_prefix(root).ok().map(Path::to_path_buf);
    }
    /// The path's components as text, `\\` and `/` alike, the verbatim
    /// prefix dropped (`\\?\UNC\server` becomes `\\server`).
    fn parts(p: &Path) -> Vec<String> {
        let s = p.to_string_lossy();
        let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            s.into_owned()
        };
        s.replace('\\', "/")
            .split('/')
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect()
    }
    /// Case fold that never changes a character's width: ASCII letters, and
    /// other letters whose lowercase is one character of the same length
    /// (so the Kelvin sign or a dotted capital I stay themselves).
    fn fold_char(c: char) -> char {
        if c.is_ascii() {
            return c.to_ascii_lowercase();
        }
        let mut low = c.to_lowercase();
        match (low.next(), low.next()) {
            (Some(l), None) if l.len_utf8() == c.len_utf8() => l,
            _ => c,
        }
    }
    let same = |a: &str, b: &str| {
        a.chars().count() == b.chars().count()
            && a.chars()
                .zip(b.chars())
                .all(|(x, y)| fold_char(x) == fold_char(y))
    };
    let (p, r) = (parts(path), parts(root));
    if p.len() < r.len() || !p.iter().zip(&r).all(|(a, b)| same(a, b)) {
        return None;
    }
    // The rest keeps the path's own spelling.
    Some(p[r.len()..].iter().collect())
}

/// The sites `fetch` may reach this session besides `[egress] allow`:
/// the hosts the user allowed (an answered ask), and whether every
/// public host is allowed (`[web] fetch = "allow"`, the default). Shared
/// by every clone, never saved. Private addresses stay refused whatever
/// this holds: the fetch tool checks them on every call.
#[derive(Debug, Clone, Default)]
pub struct WebGrants {
    hosts: std::sync::Arc<std::sync::RwLock<Vec<String>>>,
    open: bool,
}

impl WebGrants {
    /// Grants that ask before a new site (`[web] fetch = "ask"`).
    pub fn asking() -> Self {
        Self::default()
    }

    /// Grants that let every public host through (`[web] fetch = "allow"`).
    pub fn open() -> Self {
        Self {
            open: true,
            ..Self::default()
        }
    }

    /// True when every public host may be fetched without an ask.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Lets `fetch` reach `host` for the rest of the session.
    pub fn grant(&self, host: &str) {
        let host = host.trim().to_ascii_lowercase();
        let mut g = self.hosts.write().unwrap_or_else(|e| e.into_inner());
        if !host.is_empty() && !g.contains(&host) {
            g.push(host);
        }
    }

    /// The hosts the user allowed this session, in the order allowed.
    pub fn hosts(&self) -> Vec<String> {
        self.hosts.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// True when `host` is open or was allowed this session.
    pub fn allows(&self, host: &str) -> bool {
        self.open || self.granted(host)
    }

    /// True when the user allowed `host` this session (exact name).
    pub fn granted(&self, host: &str) -> bool {
        let host = host.trim().to_ascii_lowercase();
        self.hosts
            .read()
            .map(|g| g.contains(&host))
            .unwrap_or(false)
    }

    /// Drops the session's site grants; the number dropped.
    pub fn forget(&self) -> usize {
        let mut g = self.hosts.write().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g).len()
    }
}

/// The workspace root plus any extra read-only roots, all canonical.
#[derive(Debug, Clone)]
pub struct Fence {
    workspace: PathBuf,
    extra_roots: Vec<PathBuf>,
    /// Folders the user let the agent read for this session (an answered
    /// ask): shared by every clone of this fence, never saved.
    grants: std::sync::Arc<std::sync::RwLock<Vec<PathBuf>>>,
    /// Where the shell ended its last successful call (`cd sub` lasts):
    /// shared like the grants, never outside the readable folders.
    shell_cwd: std::sync::Arc<std::sync::RwLock<Option<PathBuf>>>,
    /// The sites `fetch` may reach this session (see [`WebGrants`]).
    web: WebGrants,
    /// Folders the user added for this session with read and write
    /// access (`/add-dir`): shared like the grants, never saved. Inside
    /// one the same rules hold as in the workspace (`.git` and `.govrun`
    /// are not written).
    write_roots: std::sync::Arc<std::sync::RwLock<Vec<PathBuf>>>,
    /// Where the edit and write tools keep pre-images (see
    /// [`crate::checkpoint`]); shared, set once the session is known.
    checkpoints: std::sync::Arc<std::sync::RwLock<Option<std::sync::Arc<Checkpoints>>>>,
    /// Files the shell wrote in the system temp folder this session:
    /// shared like the grants, never saved.
    temp_written: std::sync::Arc<std::sync::RwLock<std::collections::HashSet<PathBuf>>>,
}

impl Fence {
    pub fn new(workspace: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            workspace: std::fs::canonicalize(workspace)?,
            extra_roots: Vec::new(),
            grants: Default::default(),
            shell_cwd: Default::default(),
            temp_written: Default::default(),
            // Closed until the session says otherwise: the harness opens
            // it for `[web] fetch = "allow"` (the user config's default).
            web: WebGrants::asking(),
            write_roots: Default::default(),
            checkpoints: Default::default(),
        })
    }

    /// Lets the agent read and write `folder` (canonical) for the rest of
    /// the session (`/add-dir`).
    pub fn add_write_root(&self, folder: PathBuf) {
        let mut g = self.write_roots.write().unwrap_or_else(|e| e.into_inner());
        if !g.contains(&folder) {
            g.push(folder);
        }
    }

    /// The live list behind [`Self::write_roots`], shared so the safety
    /// floor reads the folders added so far at each call.
    pub fn write_roots_shared(&self) -> std::sync::Arc<std::sync::RwLock<Vec<PathBuf>>> {
        self.write_roots.clone()
    }

    /// The folders added for this session with read and write access.
    pub fn write_roots(&self) -> Vec<PathBuf> {
        self.write_roots
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Keeps the edit and write tools' pre-images in `store` from now on.
    pub fn set_checkpoints(&self, store: std::sync::Arc<Checkpoints>) {
        if let Ok(mut g) = self.checkpoints.write() {
            *g = Some(store);
        }
    }

    /// Where pre-images are kept, once the session set it.
    pub fn checkpoints(&self) -> Option<std::sync::Arc<Checkpoints>> {
        self.checkpoints.read().ok().and_then(|g| g.clone())
    }

    /// This fence with `web` as its site grants (a child shares its
    /// parent's; the session's `[web] fetch` setting picks the kind).
    pub fn with_web_grants(mut self, web: WebGrants) -> Self {
        self.web = web;
        self
    }

    /// The sites `fetch` may reach this session.
    pub fn web(&self) -> &WebGrants {
        &self.web
    }

    /// Adds readable roots. Roots that do not exist are skipped.
    pub fn with_extra_roots(mut self, roots: &[PathBuf]) -> Self {
        for r in roots {
            if let Ok(c) = std::fs::canonicalize(r) {
                if !self.extra_roots.contains(&c) {
                    self.extra_roots.push(c);
                }
            }
        }
        self
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn extra_roots(&self) -> &[PathBuf] {
        &self.extra_roots
    }

    /// Lets the agent read `folder` (canonical) for the rest of the
    /// session.
    pub fn grant(&self, folder: PathBuf) {
        let mut g = self.grants.write().unwrap_or_else(|e| e.into_inner());
        if !g.contains(&folder) {
            g.push(folder);
        }
    }

    /// The live list behind [`Self::grants`], shared so the safety floor
    /// reads the folders granted so far at each call.
    pub fn grants_shared(&self) -> std::sync::Arc<std::sync::RwLock<Vec<PathBuf>>> {
        self.grants.clone()
    }

    /// The session's grants.
    pub fn grants(&self) -> Vec<PathBuf> {
        self.grants.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// True when `p` (canonical) is in the workspace, a readable folder
    /// or a session grant.
    pub fn readable(&self, p: &Path) -> bool {
        let fold = cfg!(windows);
        path_within(p, &self.workspace, fold).is_some()
            || self
                .extra_roots
                .iter()
                .any(|r| path_within(p, r, fold).is_some())
            || self
                .grants()
                .iter()
                .chain(self.write_roots().iter())
                .any(|r| path_within(p, r, fold).is_some())
    }

    /// The files the shell wrote in the temp folder this session.
    pub fn temp_written(&self) -> std::collections::HashSet<PathBuf> {
        self.temp_written
            .read()
            .map(|w| w.clone())
            .unwrap_or_default()
    }

    /// Notes files a shell call wrote in the temp folder, as written and
    /// as the disk spells them.
    pub fn note_temp_writes(&self, paths: &[String]) {
        if let Ok(mut w) = self.temp_written.write() {
            for p in paths.iter().map(PathBuf::from) {
                if let Ok(c) = std::fs::canonicalize(&p) {
                    w.insert(c);
                }
                w.insert(p);
            }
        }
    }

    /// The folder the next shell call starts in: where the last one
    /// ended, while it still exists and is readable; else the workspace.
    pub fn shell_cwd(&self) -> PathBuf {
        let kept = self.shell_cwd.read().ok().and_then(|c| c.clone());
        match kept {
            Some(c) if c.is_dir() && self.readable(&c) => c,
            _ => self.workspace.clone(),
        }
    }

    /// Moves the shell to `dir` (where a call ended). Refused, and the
    /// shell stays, when `dir` is outside the readable folders; the
    /// folder it stays in is the error.
    pub fn set_shell_cwd(&self, dir: &Path) -> Result<(), PathBuf> {
        let c = std::fs::canonicalize(dir).map_err(|_| self.shell_cwd())?;
        if !c.is_dir() || !self.readable(&c) {
            return Err(self.shell_cwd());
        }
        let next = (c != self.workspace).then_some(c);
        if let Ok(mut g) = self.shell_cwd.write() {
            *g = next;
        }
        Ok(())
    }

    /// Drops the session's grants (`/roots forget`), the folders added
    /// with `/add-dir` among them; the number dropped.
    pub fn forget_grants(&self) -> usize {
        let mut g = self.grants.write().unwrap_or_else(|e| e.into_inner());
        let mut w = self.write_roots.write().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g).len() + std::mem::take(&mut *w).len()
    }

    /// Resolves a path for reading: inside the workspace or an extra root.
    /// Relative paths join the workspace; `~` is not expanded.
    pub fn resolve(&self, p: &str) -> Result<PathBuf, FenceError> {
        let full = self.physical(p)?;
        let fold = cfg!(windows);
        if path_within(&full, &self.workspace, fold).is_some()
            || self
                .extra_roots
                .iter()
                .any(|r| path_within(&full, r, fold).is_some())
            || self
                .grants()
                .iter()
                .chain(self.write_roots().iter())
                .any(|r| path_within(&full, r, fold).is_some())
        {
            Ok(full)
        } else {
            Err(FenceError::Outside(full))
        }
    }

    /// Resolves a path for writing: inside the workspace (or a folder the
    /// user added with `/add-dir`), not inside any `.git` folder (nested
    /// repositories included) and not under that root's `.govrun` folder.
    pub fn resolve_write(&self, p: &str) -> Result<PathBuf, FenceError> {
        let full = self.physical(p)?;
        let fold = cfg!(windows);
        let in_ws = path_within(&full, &self.workspace, fold);
        let added = in_ws.is_none();
        let rel = in_ws.or_else(|| {
            self.write_roots()
                .iter()
                .find_map(|r| path_within(&full, r, fold))
        });
        let Some(rel) = rel else {
            return Err(FenceError::Outside(full));
        };
        // Under a folder added with `/add-dir` (`~/code`, say), every
        // project inside keeps its own `.git` and `.govrun`: refused in any
        // component, without case, on the canonical path (a link route
        // lands here resolved).
        if added {
            let hit = |name: &str| {
                rel.components().any(|c| match c {
                    Component::Normal(x) => x.to_string_lossy().eq_ignore_ascii_case(name),
                    _ => false,
                })
            };
            if hit(".git") {
                return Err(FenceError::GitReadOnly(full));
            }
            if hit(".govrun") {
                return Err(FenceError::HarnessReadOnly(full));
            }
        }
        if rel
            .components()
            .any(|c| c == Component::Normal(".git".as_ref()))
        {
            return Err(FenceError::GitReadOnly(full));
        }
        // The brief, sessions, memory and spill steer the harness; the model
        // may read them but never write them. Compared without case, since
        // macOS and Windows file systems fold it (`.GOVRUN/brief.md`).
        // This fences the file tools; the floor blocks shell writes into
        // `.govrun` (a command such as `echo x > .govrun/brief.md`).
        if let Some(Component::Normal(first)) = rel.components().next()
            && first.to_string_lossy().eq_ignore_ascii_case(".govrun")
        {
            return Err(FenceError::HarnessReadOnly(full));
        }
        Ok(full)
    }

    /// The path relative to the workspace when inside it, for display.
    pub fn display(&self, p: &Path) -> String {
        match p.strip_prefix(&self.workspace) {
            Ok(r) if r.as_os_str().is_empty() => ".".to_string(),
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => p.to_string_lossy().into_owned(),
        }
    }

    /// Canonical form of `p`: the longest existing ancestor is canonicalised
    /// (following symlinks), the missing tail is normalised lexically.
    fn physical(&self, p: &str) -> Result<PathBuf, FenceError> {
        if p.trim().is_empty() {
            return Err(FenceError::Empty);
        }
        let raw = Path::new(p);
        let joined = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.workspace.join(raw)
        };
        let mut existing = None;
        for anc in joined.ancestors() {
            if let Ok(c) = std::fs::canonicalize(anc) {
                existing = Some((anc.to_path_buf(), c));
                break;
            }
        }
        let Some((anc, mut out)) = existing else {
            return Err(FenceError::Outside(joined));
        };
        let tail = joined.strip_prefix(&anc).unwrap_or(Path::new(""));
        let mut probe = anc.clone();
        for comp in tail.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                    probe.pop();
                }
                Component::Normal(name) => {
                    probe.push(name);
                    // Exists as a link but did not canonicalise: dangling.
                    if std::fs::symlink_metadata(&probe).is_ok() {
                        return Err(FenceError::DanglingLink(probe));
                    }
                    out.push(name);
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(FenceError::Outside(joined));
                }
            }
        }
        Ok(out)
    }
}
