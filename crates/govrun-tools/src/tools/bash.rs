//! `bash`: a shell command in the fenced folder, scrubbed environment,
//! process-group kill on timeout, head/tail output with the full text spilled.

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use govrun_provider::ToolSpec;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::mpsc;

use super::{ceil_boundary, floor_boundary};
use crate::{
    Fence, Intent, Limits, Shape, ShapeClass, Tool, ToolCall, ToolCx, ToolError, ToolKind,
    ToolOutcome, parse, secrets,
};

/// Output kept in memory at most; beyond this only the tail is kept.
const MEMORY_FACTOR: usize = 64;
/// How long readers may keep draining after the shell exits or is killed.
const DRAIN: Duration = Duration::from_millis(500);
/// Fixed read size, so a newline-free stream cannot grow a single buffer.
const CHUNK: usize = 8 * 1024;

/// Variables passed through from the parent when present, on Unix.
pub const UNIX_BASE_ENV: &[&str] = &["PATH", "HOME", "LANG", "TERM"];
/// Variables passed through from the parent when present, on Windows: a
/// child without `SystemRoot` cannot even load its DLLs, and the profile
/// folders are where Git Bash, npm and pip keep their state.
pub const WINDOWS_BASE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "TERM",
    "SystemRoot",
    "SystemDrive",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PATHEXT",
    "COMSPEC",
    "WINDIR",
];
#[cfg(not(windows))]
const BASE_ENV: &[&str] = UNIX_BASE_ENV;
#[cfg(windows)]
const BASE_ENV: &[&str] = WINDOWS_BASE_ENV;

/// What the bash tool says on Windows when no `bash.exe` is on PATH.
pub const NO_BASH: &str = "bash not found · install Git for Windows";

/// The first `name` on `path` (a PATH-style list), trying each of `exts`
/// (such as `.exe` from PATHEXT; `""` for the bare name). Entries that are
/// not absolute (`.`, `bin`, empty) are skipped, so a program planted in
/// the working folder never wins.
pub fn find_program(
    name: &str,
    path: &std::ffi::OsStr,
    exts: &[&str],
) -> Option<std::path::PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| exts.iter().map(move |e| dir.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// Picks the bash for Windows from `candidates` in order: the first that
/// exists and does not live under `system_root` (`System32\bash.exe` is
/// the WSL launcher, which runs commands in another OS) or in the store's
/// `WindowsApps` alias folder.
pub fn choose_bash(
    candidates: &[std::path::PathBuf],
    system_root: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let text = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    candidates
        .iter()
        .filter(|p| p.is_absolute() && p.is_file())
        .find(|p| {
            let t = text(p);
            let under_system = system_root.is_some_and(|r| {
                let r = text(r);
                !r.is_empty() && t.starts_with(&format!("{}\\", r.trim_end_matches('\\')))
            });
            // With `SystemRoot` unset, the WSL launcher is still recognised
            // by its folder.
            let wsl_launcher = t.ends_with("\\system32\\bash.exe");
            !under_system && !wsl_launcher && !t.contains("\\windowsapps\\")
        })
        .cloned()
}

/// Where Git for Windows keeps bash under `git_root`.
pub fn git_bash_paths(git_root: &std::path::Path) -> [std::path::PathBuf; 2] {
    [
        git_root.join("bin").join("bash.exe"),
        git_root.join("usr").join("bin").join("bash.exe"),
    ]
}

/// Bash on Windows: Git for Windows first (under Program Files, the user's
/// Programs folder, or next to the `git.exe` on PATH), then any other
/// `bash.exe` on PATH (MSYS2); never the WSL launcher.
#[cfg(windows)]
fn windows_bash() -> Option<std::path::PathBuf> {
    let var = |k: &str| std::env::var_os(k).map(std::path::PathBuf::from);
    let mut candidates = Vec::new();
    for root in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(r) = var(root) {
            candidates.extend(git_bash_paths(&r.join("Git")));
        }
    }
    if let Some(l) = var("LOCALAPPDATA") {
        candidates.extend(git_bash_paths(&l.join("Programs").join("Git")));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    // git.exe lives in <Git>\cmd or <Git>\bin.
    if let Some(git) = find_program("git", &path, &[".exe"])
        && let Some(root) = git.parent().and_then(|d| d.parent())
    {
        candidates.extend(git_bash_paths(root));
    }
    for dir in std::env::split_paths(&path).filter(|d| d.is_absolute()) {
        candidates.push(dir.join("bash.exe"));
    }
    choose_bash(&candidates, var("SystemRoot").as_deref())
}

/// `arg` quoted for a Windows command line, always inside double quotes,
/// with backslashes before a quote doubled and quotes escaped, so the
/// receiving program (MSYS bash) sees exactly one argument and never
/// globs it or reads it as an `@file`.
pub fn quote_windows_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut slashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    command: String,
    timeout_s: Option<u64>,
    cwd: Option<String>,
}

pub struct BashTool {
    limits: Arc<Limits>,
}

impl BashTool {
    pub fn new(limits: Arc<Limits>) -> Self {
        Self { limits }
    }
}

/// Variables sensor commands (formatters, linters, test runners) need on
/// top of [`BASE_ENV`]: toolchain homes, the active virtualenv, the temp
/// dir, and on Windows the profile folders npm and pip use.
#[cfg(not(windows))]
const SENSOR_ENV: &[&str] = &["CARGO_HOME", "RUSTUP_HOME", "VIRTUAL_ENV", "TMPDIR"];
#[cfg(windows)]
const SENSOR_ENV: &[&str] = &[
    "CARGO_HOME",
    "RUSTUP_HOME",
    "VIRTUAL_ENV",
    "TMPDIR",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
];

/// The environment a sensor child gets: [`BASE_ENV`], [`SENSOR_ENV`] and
/// the user's `env_allow` names, without secret-looking names, as present
/// in this process.
pub fn sensor_env(env_allow: &[String]) -> Vec<(String, std::ffi::OsString)> {
    let mut names: Vec<String> = BASE_ENV
        .iter()
        .chain(SENSOR_ENV)
        .map(|s| s.to_string())
        .chain(env_allow.iter().cloned())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .filter(|n| !secret_name(n))
        .filter_map(|n| std::env::var_os(&n).map(|v| (n, v)))
        .collect()
}

/// Names that never reach a child process, whatever the allowlist says.
pub fn secret_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    matches!(
        n.as_str(),
        "ANTHROPIC_API_KEY"
            | "OPENAI_API_KEY"
            | "GOOGLE_API_KEY"
            | "DATABASE_URL"
            // Ends in `_ID`, so no suffix below catches it; with the secret
            // key it is half a credential, and it names the account.
            | "AWS_ACCESS_KEY_ID"
    ) || [
        "_TOKEN",
        "_SECRET",
        "_KEY",
        "_PASSWORD",
        "_APIKEY",
        "_PASS",
        "_CREDENTIALS",
    ]
    .iter()
    .any(|s| n.ends_with(s))
}

/// Captured output: everything up to a memory bound, then only the tail.
pub struct Capture {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    limit: usize,
    tail_limit: usize,
    dropped: usize,
    stderr_lines: usize,
}

impl Capture {
    /// Keeps the first `limit` bytes, then only the last `tail_limit`.
    pub fn new(limit: usize, tail_limit: usize) -> Capture {
        Capture {
            head: Vec::new(),
            tail: Default::default(),
            limit,
            tail_limit,
            dropped: 0,
            stderr_lines: 0,
        }
    }

    pub fn push(&mut self, err: bool, chunk: &[u8]) {
        if err {
            // Approximate: counts line breaks seen on stderr.
            self.stderr_lines += chunk.iter().filter(|b| **b == b'\n').count();
        }
        let room = self.limit.saturating_sub(self.head.len());
        let (h, rest) = chunk.split_at(room.min(chunk.len()));
        self.head.extend_from_slice(h);
        for &b in rest {
            if self.tail.len() == self.tail_limit {
                self.tail.pop_front();
                self.dropped += 1;
            }
            self.tail.push_back(b);
        }
    }

    pub fn text(self) -> String {
        let mut s = String::from_utf8_lossy(&self.head).into_owned();
        if !self.tail.is_empty() {
            if self.dropped > 0 {
                s.push_str(&format!("\n[… {} bytes not kept]\n", self.dropped));
            }
            let t: Vec<u8> = self.tail.into_iter().collect();
            s.push_str(&String::from_utf8_lossy(&t));
        }
        s
    }
}

pub fn reader(
    mut src: impl AsyncRead + Unpin + Send + 'static,
    err: bool,
    tx: mpsc::UnboundedSender<(bool, Vec<u8>)>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; CHUNK];
        loop {
            match src.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send((err, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

/// How often the latest output line goes to the pane at most.
const LIVE_EVERY: Duration = Duration::from_millis(200);
/// Recent output kept to redact over (a secret can span lines).
const LIVE_TAIL: usize = 4096;

/// The latest non-empty line of a running command's output, for the row.
#[derive(Default)]
pub(crate) struct LiveTail {
    tail: String,
    last: Option<Instant>,
}

impl LiveTail {
    /// Takes a chunk; at most every [`LIVE_EVERY`] hands the sink the
    /// latest line, redacted over the recent output, ANSI and control
    /// characters removed.
    pub(crate) fn feed(&mut self, chunk: &[u8], sink: &(dyn Fn(&str) + Sync)) {
        self.tail.push_str(&String::from_utf8_lossy(chunk));
        if self.tail.len() > LIVE_TAIL {
            let mut cut = self.tail.len() - LIVE_TAIL;
            while !self.tail.is_char_boundary(cut) {
                cut += 1;
            }
            self.tail.drain(..cut);
        }
        let now = Instant::now();
        if self
            .last
            .is_some_and(|t| now.duration_since(t) < LIVE_EVERY)
        {
            return;
        }
        let (clean, _) = secrets::redact(&strip_ansi(&self.tail));
        let line = clean
            .split(['\n', '\r'])
            .map(|l| l.chars().filter(|c| !c.is_control()).collect::<String>())
            .map(|l| l.trim().to_string())
            .rfind(|l| !l.is_empty());
        if let Some(line) = line {
            self.last = Some(now);
            sink(&line);
        }
    }
}

/// `s` without ANSI escape sequences (CSI and OSC).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('[') => {
                for n in it.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            Some(']') => {
                for n in it.by_ref() {
                    if n == '\x07' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// True while any process in the group still exists.
#[cfg(unix)]
fn group_alive(pgid: i32) -> bool {
    // SAFETY: signal 0 performs only the existence and permission check.
    unsafe { libc::kill(-pgid, 0) == 0 }
}

/// Kills the child's process group, if it still has members.
#[cfg(unix)]
pub fn kill_group(pid: Option<u32>) {
    if let Some(pgid) = pid.and_then(|p| i32::try_from(p).ok()) {
        if group_alive(pgid) {
            // SAFETY: kill(2) with a negative pid signals the process group the
            // child leads (it was started in its own group); no memory is touched.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

/// Kills the child's process group when dropped while armed: a run that is
/// cancelled (its future dropped) takes every descendant with it, not only
/// the `sh` leader that kill-on-drop reaches.
struct GroupGuard {
    pid: Option<u32>,
    armed: bool,
    /// The leader has been reaped: its pid may belong to someone else now.
    reaped: bool,
    /// Windows: the job holding the whole tree.
    #[cfg(windows)]
    job: Option<super::winjob::Job>,
}

impl GroupGuard {
    /// Ends the command and everything it started.
    fn kill(&self) {
        #[cfg(windows)]
        {
            match &self.job {
                Some(job) => job.terminate(),
                // Without a job, the pid is only safe to use while the
                // leader has not been reaped.
                None if !self.reaped => kill_group(self.pid),
                None => {}
            }
        }
        #[cfg(not(windows))]
        kill_group(self.pid);
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if self.armed {
            self.kill();
        }
    }
}

/// Kills the child and every process it started (`taskkill /T /F`), for
/// when no job could be made. Only valid while the child is not reaped.
#[cfg(windows)]
pub fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        let taskkill = std::env::var_os("SystemRoot")
            .map(|r| {
                std::path::PathBuf::from(r)
                    .join("System32")
                    .join("taskkill.exe")
            })
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows\System32\taskkill.exe"));
        let _ = std::process::Command::new(taskkill)
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(any(unix, windows)))]
pub fn kill_group(_pid: Option<u32>) {}

/// Keeps the first 60 % and last 40 % of `cap` bytes around a gap.
pub(crate) fn split_for_spill(text: &str, cap: usize) -> Option<(&str, &str)> {
    if text.len() <= cap {
        return None;
    }
    let head_end = floor_boundary(text, cap * 6 / 10);
    let tail_start = ceil_boundary(text, text.len() - (cap - cap * 6 / 10));
    Some((&text[..head_end], &text[tail_start..]))
}

fn cwd_for(
    input: &Input,
    fence: &Fence,
    default: &std::path::Path,
) -> Result<std::path::PathBuf, ToolError> {
    cwd_in(input.cwd.as_deref(), fence, default)
}

/// The folder a shell call starts in: `cwd` resolved as a write inside
/// the fence, else `default` (the session's shell folder). A `cwd`
/// outside the fence starts in `default` and moves there first (see
/// [`moved_to`]).
pub(crate) fn cwd_in(
    cwd: Option<&str>,
    fence: &Fence,
    default: &std::path::Path,
) -> Result<std::path::PathBuf, ToolError> {
    match cwd.map(home_expanded) {
        Some(c) => match fence.resolve_write(&c) {
            Err(crate::FenceError::Outside(_)) => Ok(default.to_path_buf()),
            r => Ok(r?),
        },
        None => Ok(default.to_path_buf()),
    }
}

/// A `cwd` outside the fence: the folder the shell moves to before the
/// command, as a `cd` in the command would. The floor judges that move
/// (a `cd` outside the workspace) and each write from there; the fence
/// never opens for it. `None` when not named or inside the fence.
pub(crate) fn moved_to(cwd: Option<&str>, fence: &Fence) -> Option<std::path::PathBuf> {
    let c = home_expanded(cwd?);
    match fence.resolve_write(&c) {
        Err(crate::FenceError::Outside(_)) => {
            let p = std::path::Path::new(&c);
            Some(if p.is_absolute() {
                p.to_path_buf()
            } else {
                fence.workspace().join(p)
            })
        }
        _ => None,
    }
}

/// A `cwd` of `~` or `~/x` as the home folder's path, as a shell's `cd`
/// reads it; anything else as given.
fn home_expanded(c: &str) -> String {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    match (c.strip_prefix('~'), home) {
        (Some(rest), Some(h)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            format!("{}{rest}", h.to_string_lossy())
        }
        _ => c.to_string(),
    }
}

/// `command` run after a move to `dir`: the shell stops when it cannot
/// move there.
pub(crate) fn after_move(command: &str, dir: Option<&std::path::Path>) -> String {
    match dir {
        Some(d) => {
            let q = d.to_string_lossy().replace('\'', "'\\''");
            format!("cd -- '{q}' || exit 1\n{command}")
        }
        None => command.to_string(),
    }
}

/// The intent of shell `command` run in `cwd`: its shape, whether it
/// writes, and the folder as its one path. `kind` and `summary` are the
/// caller's (bash, or a job's start).
pub(crate) fn shell_intent(
    command: &str,
    fence: &Fence,
    cwd: std::path::PathBuf,
    moved: Option<&std::path::Path>,
    kind: ToolKind,
    label: &str,
) -> Intent {
    let shape = Shape::of_session(
        command,
        fence.workspace(),
        moved.unwrap_or(&cwd),
        &fence.temp_written(),
    );
    let read_only = shape.classes.iter().all(|c| *c == ShapeClass::Read);
    Intent {
        kind,
        summary: format!("{label} · {}", shape.summary),
        // The folder the command runs in: the one `cwd` moves to, so
        // path rules and the audit name it.
        paths: vec![moved.map_or(cwd, std::path::Path::to_path_buf)],
        writes: !read_only,
        network: None,
        shape: Some(shape),
    }
}

/// The shell for `script` in `cwd`, as bash runs it: `sh -c` in its own
/// process group (bash.exe on Windows), the environment cleared to the
/// base names, the allowlist and the session's set variables, no stdin,
/// both outputs piped, killed on drop.
pub(crate) fn shell_command(
    script: &str,
    cwd: &std::path::Path,
    cx: &ToolCx<'_>,
) -> Result<Command, ToolError> {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(script);
        // Own process group, so a timeout kills every descendant.
        c.process_group(0);
        c
    };
    // Windows runs the same shell language through bash.exe; never cmd,
    // whose quoting and builtins differ from what the model writes.
    #[cfg(windows)]
    let mut cmd = {
        let bash = windows_bash().ok_or_else(|| {
            ToolError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, NO_BASH))
        })?;
        let mut c = Command::new(bash);
        c.arg("-c").raw_arg(quote_windows_arg(script));
        c
    };
    #[cfg(not(any(unix, windows)))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(script);
        c
    };
    cmd.current_dir(cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for name in BASE_ENV
        .iter()
        .map(|s| s.to_string())
        .chain(cx.env_allow.iter().cloned())
    {
        if secret_name(&name) {
            continue;
        }
        if let Some(v) = std::env::var_os(&name) {
            cmd.env(&name, v);
        }
    }
    // The safety floor's child context: a nested `govrun` re-checks
    // itself against the gate that ran this call.
    for (k, v) in &cx.env_set {
        cmd.env(k, v);
    }
    // Marks the session: `govrun hook|mcp add|approve|remove` refuse,
    // except on the one call the user answered `y` to on its
    // `harness-config` ask (its marker came in `env_set`).
    if !cx
        .env_set
        .iter()
        .any(|(k, _)| k == govrun_core::ext::SESSION_MARKER)
    {
        cmd.env(govrun_core::ext::SESSION_MARKER, "1");
    }
    Ok(cmd)
}

/// True while any process in the group led by `pid` still exists.
#[cfg(unix)]
pub(crate) fn group_exists(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(group_alive)
}

/// Sends TERM to the group led by `pid`, if it still has members.
#[cfg(unix)]
pub(crate) fn term_group(pid: u32) {
    if let Ok(pgid) = i32::try_from(pid)
        && group_alive(pgid)
    {
        // SAFETY: kill(2) with a negative pid signals the process group
        // the child leads; no memory is touched.
        unsafe {
            libc::kill(-pgid, libc::SIGTERM);
        }
    }
}

pub async fn drain(
    rx: &mut mpsc::UnboundedReceiver<(bool, Vec<u8>)>,
    capture: &mut Capture,
) -> bool {
    let until = tokio::time::Instant::now() + DRAIN;
    loop {
        tokio::select! {
            m = rx.recv() => match m {
                Some((err, chunk)) => capture.push(err, &chunk),
                None => return true,
            },
            _ = tokio::time::sleep_until(until) => {
                while let Ok((err, chunk)) = rx.try_recv() {
                    capture.push(err, &chunk);
                }
                return false;
            }
        }
    }
}

#[async_trait]
impl Tool for BashTool {
    fn spec(&self) -> ToolSpec {
        crate::spec::bash(&self.limits)
    }

    fn intent(&self, call: &ToolCall, fence: &Fence) -> Result<Intent, ToolError> {
        let input: Input = parse(call)?;
        // The session's shell folder (`cd sub` in an earlier call lasts).
        let cwd = cwd_for(&input, fence, &fence.shell_cwd())?;
        let moved = moved_to(input.cwd.as_deref(), fence);
        Ok(shell_intent(
            &input.command,
            fence,
            cwd,
            moved.as_deref(),
            ToolKind::Bash,
            "bash",
        ))
    }

    async fn run(&self, call: &ToolCall, cx: &ToolCx<'_>) -> Result<ToolOutcome, ToolError> {
        self.execute(call, cx).await.map(|(out, _)| out)
    }
}

/// What a bash run left besides its outcome: the whole (redacted) output,
/// the exit word, and the spill key when the middle was spilled. The
/// `test` tool parses it.
pub(crate) struct Executed {
    pub full: String,
    pub code: String,
    pub timed_out: bool,
    pub spilled: Option<String>,
}

impl BashTool {
    pub(crate) async fn execute(
        &self,
        call: &ToolCall,
        cx: &ToolCx<'_>,
    ) -> Result<(ToolOutcome, Executed), ToolError> {
        let input: Input = parse(call)?;
        if input.command.trim().is_empty() {
            return Err(ToolError::BadInput("command is empty".into()));
        }
        // Same cwd rule as intent(), so the shape the gate saw is the one
        // run: the intent's folder when the gate saw one.
        let cwd = match cx.intent.and_then(|i| i.paths.first()) {
            Some(p) if input.cwd.is_none() => p.clone(),
            _ => cwd_for(&input, cx.fence, &cx.fence.shell_cwd())?,
        };
        let moved = moved_to(input.cwd.as_deref(), cx.fence);
        cx.check(moved.as_deref().unwrap_or(&cwd))?;
        if !cwd.is_dir() {
            return Err(ToolError::NotFound(cwd));
        }
        let shape = Shape::of_session(
            &input.command,
            cx.fence.workspace(),
            moved.as_deref().unwrap_or(&cwd),
            &cx.fence.temp_written(),
        );
        let command = after_move(&input.command, moved.as_deref());
        let limit = cx.limits.bash_timeout;
        let timeout = input
            .timeout_s
            .map(Duration::from_secs)
            .unwrap_or(limit)
            .min(limit);

        // Where the shell ends, written by an exit trap to a file outside
        // the workspace (never into the output the model reads).
        #[cfg(unix)]
        let cwd_file = {
            // Unique per run: calls (and tests) run side by side.
            static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::env::temp_dir().join(format!("govrun-cwd-{}-{n}", std::process::id()))
        };
        #[cfg(unix)]
        let script =
            format!("trap 'pwd -P > \"$GOVRUN_SHELL_CWD_FILE\" 2>/dev/null' EXIT\n{command}");
        #[cfg(not(unix))]
        let script = command;
        let mut cmd = shell_command(&script, &cwd, cx)?;
        // Created here first (never a file someone else placed there);
        // without it the shell's folder is simply not kept.
        #[cfg(unix)]
        if std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&cwd_file)
            .is_ok()
        {
            cmd.env("GOVRUN_SHELL_CWD_FILE", &cwd_file);
        }

        let started = Instant::now();
        let mut child = {
            // Never mid-way through a descriptor handed to another child.
            let _spawning = govrun_core::spawnlock::spawning();
            cmd.spawn()?
        };
        let pid = child.id();
        let mut guard = GroupGuard {
            pid,
            armed: true,
            reaped: false,
            #[cfg(windows)]
            job: child.raw_handle().and_then(super::winjob::Job::for_process),
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let r1 = reader(child.stdout.take().expect("piped"), false, tx.clone());
        let r2 = reader(child.stderr.take().expect("piped"), true, tx);
        let cap = cx.limits.bash_output_cap.max(16);
        let mut capture = Capture {
            head: Vec::new(),
            tail: Default::default(),
            limit: cap.saturating_mul(MEMORY_FACTOR),
            tail_limit: cap,
            dropped: 0,
            stderr_lines: 0,
        };
        // A huge timeout (the policy clamps it, a caller may not) must not
        // overflow the clock: past a month it is as good as none.
        let now = tokio::time::Instant::now();
        let deadline = now
            .checked_add(timeout)
            .unwrap_or_else(|| now + Duration::from_secs(30 * 24 * 3600));

        let mut live = LiveTail::default();
        let status = loop {
            tokio::select! {
                Some((err, chunk)) = rx.recv() => {
                    if let Some(sink) = cx.live {
                        live.feed(&chunk, sink);
                    }
                    capture.push(err, &chunk)
                }
                st = child.wait() => {
                    guard.reaped = true;
                    break Some(st?);
                }
                _ = tokio::time::sleep_until(deadline) => break None,
            }
        };
        let timed_out = status.is_none();
        if timed_out {
            // The leader is still running: kill the whole group, then reap.
            guard.kill();
            let _ = child.start_kill();
            let _ = child.wait().await;
            guard.reaped = true;
        }
        // Drain what is left. Background children still holding the pipes are
        // killed with the group (only while it has members) after a grace.
        if !drain(&mut rx, &mut capture).await {
            guard.kill();
            r1.abort();
            r2.abort();
            while let Ok((err, chunk)) = rx.try_recv() {
                capture.push(err, &chunk);
            }
        }
        // Finished normally: the group is no longer the guard's to kill.
        guard.armed = false;
        let elapsed = started.elapsed();
        let stderr_lines = capture.stderr_lines;
        let (full, redactions) = secrets::redact(&capture.text());

        let mut spilled: Option<String> = None;
        let mut text = match split_for_spill(&full, cap) {
            None => full.clone(),
            Some((head, tail)) => {
                // The spill file holds the whole (redacted) output.
                let h = cx.spill.put(&call.id, &full);
                spilled = Some(h.key.to_string());
                let gap = full.len() - head.len() - tail.len();
                format!(
                    "{head}\n[… {gap} bytes not shown; full output ({} bytes) → read .govrun/spill/{}.txt]\n{tail}",
                    h.bytes, h.key
                )
            }
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let code = match status {
            None => "timeout".to_string(),
            Some(st) => st
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into()),
        };
        // One TOON object closes the output: exit, duration, bytes, and the
        // spill path when the middle was spilled.
        let mut pairs: Vec<(&str, serde_json::Value)> = vec![
            (
                "exit",
                code.parse::<i64>()
                    .map_or_else(|_| code.clone().into(), Into::into),
            ),
            ("duration", format!("{:.1}s", elapsed.as_secs_f64()).into()),
            ("bytes", full.len().into()),
        ];
        if timed_out {
            pairs.push(("timed_out", true.into()));
        }
        if let Some(key) = &spilled {
            pairs.push(("spilled", format!(".govrun/spill/{key}.txt").into()));
        }
        // What a call that ended well wrote in the temp folder is the
        // session's own: a plain delete of it later is no delete.
        if code == "0" {
            cx.fence.note_temp_writes(&shape.temp_writes);
        }
        // A call that ended well moves the session's shell to where it
        // ended, when that is inside the readable folders; one that ends
        // outside them, and not in the temp folder, says the shell stays.
        #[cfg(unix)]
        {
            let ended = std::fs::read_to_string(&cwd_file).ok();
            let _ = std::fs::remove_file(&cwd_file);
            if code == "0"
                && let Some(dir) = ended.map(|d| d.trim_end_matches('\n').to_string())
                && !dir.is_empty()
                && std::path::Path::new(&dir) != cwd.as_path()
                && let Err(stays) = cx.fence.set_shell_cwd(std::path::Path::new(&dir))
                && !crate::shape::in_temp(std::path::Path::new(&dir), Some(cx.fence.workspace()))
            {
                text.push_str(&format!(
                    "the shell stays in {}: {dir} is outside the workspace. {}\n",
                    cx.fence.display(&stays),
                    crate::fence::MOVE_HINT
                ));
            }
        }
        text.push_str(&govrun_toon::inline(&pairs));

        let short: String = input.command.chars().take(60).collect();
        let note = if timed_out { ", timed_out" } else { "" };
        let mut out = ToolOutcome::new(
            text,
            format!(
                "bash {short} → exit {code}{note}, {} bytes, {stderr_lines} stderr lines",
                full.len()
            ),
        );
        out.redactions = redactions;
        out.shape = Some(shape);
        Ok((
            out,
            Executed {
                full,
                code,
                timed_out,
                spilled,
            },
        ))
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use std::sync::Mutex;

    fn feed(t: &mut LiveTail, chunk: &[u8]) -> Vec<String> {
        let got = Mutex::new(Vec::new());
        t.feed(chunk, &|l: &str| got.lock().unwrap().push(l.to_string()));
        got.into_inner().unwrap()
    }

    #[test]
    fn the_live_line_is_the_latest_non_empty_one_without_ansi_or_control_bytes() {
        let mut t = LiveTail::default();
        let got = feed(&mut t, b"one\n\x1b[32mcompiling\x1b[0m x\x07y\r\n\n");
        assert_eq!(got, vec!["compiling xy".to_string()]);
    }

    #[test]
    fn the_live_line_is_masked_before_it_leaves_the_tool_and_throttled() {
        let mut t = LiveTail::default();
        let key = format!("AKIA{}", "QWERTYUIOPASDFGH");
        let got = feed(&mut t, format!("using {key} now\n").as_bytes());
        assert_eq!(got.len(), 1);
        assert!(!got[0].contains(&key), "{got:?}");
        // A second chunk at once is held back (at most five a second).
        assert!(feed(&mut t, b"next line\n").is_empty());
    }
}
