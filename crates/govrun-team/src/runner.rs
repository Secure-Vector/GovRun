//! Session mode: a child that runs as its own process, with its own
//! session log. [`SessionRunner`] is the one seam for any out-of-process
//! child; [`ProcessRunner`] starts a program from an argv template.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{ChildSpec, Result_, TeamError};

/// Runs one child outside this process and returns its answer.
#[async_trait]
pub trait SessionRunner: Send + Sync {
    async fn run(&self, spec: &ChildSpec, cancel: CancellationToken) -> Result<Result_, TeamError>;
}

/// Starts a program for each child. `argv` is a template: `{task}`, `{id}`,
/// `{parent}`, `{name}`, `{model}`, `{session}` and `{cost_file}` are replaced inside each
/// entry, and each entry stays one argument, so the task text never meets a
/// shell. `{task}` must appear, and only after a `--` entry, so a task that
/// starts with `-` is never read as a flag.
///
/// The environment is inherited (a provider key already in it stays off the
/// command line), plus the child's limits, which the headless child must
/// apply to itself:
///
/// - `GOVRUN_CHILD_TOOLS`: the tools it may use, comma-separated.
/// - `GOVRUN_CHILD_BUDGET_MICRO_USD`: its spend limit in micro-dollars
///   (absent when it has none).
/// - `GOVRUN_CHILD_DEPTH`: its level in the tree (1 under the top agent).
/// - `GOVRUN_CHILD_PARENT`: the parent's task id.
/// - `GOVRUN_CHILD_MODE`, `GOVRUN_CHILD_WORKSPACE`, `GOVRUN_CHILD_EGRESS`,
///   `GOVRUN_CHILD_ACKNOWLEDGED`: its safety floor context, never wider
///   than the parent's (see [`crate::floor`]); it re-checks its own.
///
/// The runner owns the two channels a child reports through; stdout (read
/// up to [`OUTPUT_CAP`]) is only ever the answer and is never parsed, since
/// the child's model writes it:
///
/// - `GOVRUN_CHILD_COST_FILE`: a file in a private directory the runner
///   creates for this run (outside the workspace, 0700 on unix). The child
///   writes its spend there in micro-dollars when it exits. A missing,
///   unparsable or over-budget value charges the whole budget.
/// - `GOVRUN_CHILD_LOG`: the session log path the runner chose
///   (`.govrun/sessions/<parent>.<name>.jsonl`); the child logs there.
///
/// A `{model}` value starting with `-` is refused, so it cannot be read as
/// a flag wherever the template places it.
#[derive(Clone)]
pub struct ProcessRunner {
    argv: Vec<String>,
    cwd: PathBuf,
    /// Arguments computed when each child starts (the session's current
    /// permissions), placed before the `--`.
    extra: Option<ExtraArgs>,
}

/// Arguments a runner computes for each child as it starts.
pub type ExtraArgs = std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>;

impl std::fmt::Debug for ProcessRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessRunner")
            .field("argv", &self.argv)
            .field("cwd", &self.cwd)
            .finish_non_exhaustive()
    }
}

/// Bytes of a session child's stdout (and stderr) kept.
pub const OUTPUT_CAP: usize = 1024 * 1024;

pub const ENV_TOOLS: &str = "GOVRUN_CHILD_TOOLS";
pub const ENV_BUDGET: &str = "GOVRUN_CHILD_BUDGET_MICRO_USD";
pub const ENV_DEPTH: &str = "GOVRUN_CHILD_DEPTH";
pub const ENV_PARENT: &str = "GOVRUN_CHILD_PARENT";
pub const ENV_COST_FILE: &str = "GOVRUN_CHILD_COST_FILE";
pub const ENV_LOG: &str = "GOVRUN_CHILD_LOG";

/// A session child's stderr line saying it waits out a usage limit
/// (`<mark>on`) or stopped waiting (`<mark>off`); the runner tells the
/// child's observer, so the parent counts it as a child waiting. Never
/// kept in the captured stderr.
pub const LIMIT_WAIT_MARK: &str = "govrun-child-limit-wait:";
/// What the child's observer is told while a session child waits.
pub const CHILD_WAIT_LINE: &str = "waiting for a usage limit";
/// The longest stderr line looked at whole; longer ones are kept as text.
const LINE_CAP: usize = 64 * 1024;

impl ProcessRunner {
    /// A runner for `argv`; refused unless `{task}` sits after a `--`.
    pub fn new(argv: Vec<String>, cwd: impl Into<PathBuf>) -> Result<Self, TeamError> {
        check_template(&argv)?;
        Ok(Self {
            argv,
            cwd: cwd.into(),
            extra: None,
        })
    }

    /// Adds arguments computed as each child starts, before the `--`.
    pub fn with_extra_args(mut self, extra: ExtraArgs) -> Self {
        self.extra = Some(extra);
        self
    }

    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    /// The argv for `spec`, placeholders filled.
    pub fn command_line(&self, spec: &ChildSpec) -> Vec<String> {
        self.command_line_with(spec, Path::new(""))
    }

    fn command_line_with(&self, spec: &ChildSpec, cost_file: &Path) -> Vec<String> {
        let cost_file = cost_file.display().to_string();
        let id = spec.id.to_string();
        let parent = spec.parent.to_string();
        let session = spec.session_log.display().to_string();
        let values: [(&str, &str); 7] = [
            ("task", &spec.task),
            ("id", &id),
            ("parent", &parent),
            ("name", &spec.name),
            ("model", &spec.model),
            ("session", &session),
            ("cost_file", &cost_file),
        ];
        self.fill_argv(&values)
    }

    /// The template filled with `values`, the extra arguments before `--`.
    fn fill_argv(&self, values: &[(&str, &str)]) -> Vec<String> {
        let mut argv: Vec<String> = self.argv.iter().map(|a| fill(a, values)).collect();
        if let Some(extra) = &self.extra {
            let at = self
                .argv
                .iter()
                .position(|a| a == "--")
                .unwrap_or(argv.len());
            argv.splice(at..at, extra());
        }
        argv
    }

    /// The limits the child receives through its environment.
    pub fn child_env(spec: &ChildSpec) -> Vec<(&'static str, String)> {
        let mut env = vec![
            (ENV_TOOLS, spec.tools.join(",")),
            (ENV_DEPTH, spec.depth.to_string()),
            (ENV_PARENT, spec.parent.to_string()),
        ];
        if let Some(b) = spec.budget_micro_usd {
            env.push((ENV_BUDGET, b.to_string()));
        }
        if let Some(f) = &spec.floor {
            env.extend(f.env());
        }
        env
    }
}

/// `{task}` must appear, and every entry holding it must come after `--`.
fn check_template(argv: &[String]) -> Result<(), TeamError> {
    let dashes = argv.iter().position(|a| a == "--");
    let mut seen = false;
    for (i, a) in argv.iter().enumerate() {
        if a.contains("{task}") {
            seen = true;
            if dashes.is_none_or(|d| i <= d) {
                return Err(TeamError::BadTemplate(
                    "{task} must come after a -- entry".into(),
                ));
            }
        }
    }
    if !seen {
        return Err(TeamError::BadTemplate("{task} is missing".into()));
    }
    Ok(())
}

/// Replaces `{key}` placeholders in one pass, so a value that itself holds
/// `{id}` is left as written.
fn fill(entry: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(entry.len());
    let mut rest = entry;
    'scan: while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        for (key, value) in values {
            let token_len = key.len() + 2;
            if tail.len() >= token_len
                && tail.as_bytes()[token_len - 1] == b'}'
                && &tail[1..token_len - 1] == *key
            {
                out.push_str(value);
                rest = &tail[token_len..];
                continue 'scan;
            }
        }
        out.push('{');
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

#[async_trait]
impl SessionRunner for ProcessRunner {
    async fn run(&self, spec: &ChildSpec, cancel: CancellationToken) -> Result<Result_, TeamError> {
        check_template(&self.argv)?;
        if spec.model.starts_with('-') && self.argv.iter().any(|a| a.contains("{model}")) {
            return Err(TeamError::BadTemplate(format!(
                "model {:?} starts with -",
                spec.model
            )));
        }
        let private = private_dir()?;
        let cost_file = private.path().join("cost");
        let argv = self.command_line_with(spec, &cost_file);
        let Some((program, args)) = argv.split_first() else {
            return Err(TeamError::BadTemplate(
                "the session command is empty".into(),
            ));
        };
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(&self.cwd)
            .envs(Self::child_env(spec))
            .env(ENV_COST_FILE, &cost_file)
            .env(ENV_LOG, &spec.session_log)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if spec.budget_micro_usd.is_none() {
            cmd.env_remove(ENV_BUDGET);
        }
        if spec.floor.is_none() {
            // An inherited context from a grandparent never reaches a
            // child spawned without one.
            for k in crate::floor::ENV_ALL {
                cmd.env_remove(k);
            }
        }
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = {
            let _spawning = govrun_core::spawnlock::spawning();
            cmd.spawn()?
        };
        let pid = child.id();
        // Tracked until reaped: a session ended by a hang-up ends it too.
        let _tracked = Tracked::new(pid);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let finished = async {
            // Forgotten the moment it is reaped, before the pipes drain:
            // its pid may belong to another process from then on.
            let reaped = async {
                let status = child.wait().await;
                _tracked.forget();
                status
            };
            let (out, err, status) = tokio::join!(
                read_capped(stdout),
                read_err(stderr, spec.observer.as_ref()),
                reaped
            );
            Ok::<_, std::io::Error>((out?, err?, status?))
        };
        let (out, err, status) = tokio::select! {
            r = finished => r?,
            _ = cancel.cancelled() => {
                kill_tree(pid).await;
                return Err(TeamError::Stopped);
            }
        };
        // The cost file is read on every way out: a child that failed
        // after spending is charged what it spent.
        let reported = tokio::select! {
            r = tokio::time::timeout(COST_READ_TIMEOUT, read_cost(cost_file.clone())) => {
                r.ok().flatten()
            }
            _ = cancel.cancelled() => None,
        };
        if !status.success() {
            let why = err.lines().next().unwrap_or("").trim().to_string();
            return Err(TeamError::ChildFailed {
                why: format!(
                    "session child exited with {}{}{}",
                    status
                        .code()
                        .map_or("a signal".to_string(), |c| c.to_string()),
                    if why.is_empty() { "" } else { ": " },
                    why
                ),
                cost_micro_usd: charge(reported.as_deref(), spec.budget_micro_usd),
                text: answer(&out).text,
            });
        }
        let mut r = answer(&out);
        r.cost_micro_usd = charge(reported.as_deref(), spec.budget_micro_usd);
        r.session_log = tokio::fs::try_exists(&spec.session_log)
            .await
            .unwrap_or(false)
            .then(|| spec.session_log.clone());
        Ok(r)
    }
}

/// Reads a pipe up to [`OUTPUT_CAP`] bytes, then drains the rest (so the
/// child never blocks on a full pipe) and notes the cut.
async fn read_capped<R: AsyncRead + Unpin>(pipe: Option<R>) -> std::io::Result<String> {
    let Some(mut pipe) = pipe else {
        return Ok(String::new());
    };
    let mut buf = Vec::new();
    (&mut pipe)
        .take(OUTPUT_CAP as u64)
        .read_to_end(&mut buf)
        .await?;
    let rest = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if rest > 0 {
        text.push_str(&format!(
            "\n[output cut at {} KiB; {rest} more bytes dropped]",
            OUTPUT_CAP / 1024
        ));
    }
    Ok(text)
}

/// Reads a child's stderr like [`read_capped`], line by line, telling
/// `observer` about its limit-wait lines ([`LIMIT_WAIT_MARK`]) and
/// keeping every other line.
pub async fn read_err<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    observer: &dyn govrun_agent::TurnObserver,
) -> std::io::Result<String> {
    let Some(mut pipe) = pipe else {
        return Ok(String::new());
    };
    let mut kept: Vec<u8> = Vec::new();
    let mut dropped: u64 = 0;
    let mut line: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let keep = |bytes: &[u8], kept: &mut Vec<u8>, dropped: &mut u64| {
        let room = OUTPUT_CAP.saturating_sub(kept.len());
        let n = room.min(bytes.len());
        kept.extend_from_slice(&bytes[..n]);
        *dropped += (bytes.len() - n) as u64;
    };
    let take_line = |line: &[u8], kept: &mut Vec<u8>, dropped: &mut u64| {
        let text = String::from_utf8_lossy(line);
        match text.trim_end().strip_prefix(LIMIT_WAIT_MARK) {
            Some("on") => observer.limit_wait(Some(CHILD_WAIT_LINE)),
            Some("off") => observer.limit_wait(None),
            _ => keep(line, kept, dropped),
        }
    };
    loop {
        let n = pipe.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        for &b in &chunk[..n] {
            line.push(b);
            if b == b'\n' || line.len() >= LINE_CAP {
                take_line(&line, &mut kept, &mut dropped);
                line.clear();
            }
        }
    }
    if !line.is_empty() {
        take_line(&line, &mut kept, &mut dropped);
    }
    let mut text = String::from_utf8_lossy(&kept).into_owned();
    if dropped > 0 {
        text.push_str(&format!(
            "\n[output cut at {} KiB; {dropped} more bytes dropped]",
            OUTPUT_CAP / 1024
        ));
    }
    Ok(text)
}

/// A private directory for one run's report files: under the system temp
/// directory (never the workspace), owner-only on unix.
fn private_dir() -> Result<tempfile::TempDir, TeamError> {
    let dir = tempfile::Builder::new().prefix("govrun-child-").tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// Bytes of a cost report read; a longer file counts as unreadable.
pub const COST_MAX_BYTES: u64 = 32;

/// How long reading the cost report may take.
const COST_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The cost report, only when it is a plain file (never a link, a fifo or
/// a device) of at most [`COST_MAX_BYTES`].
async fn read_cost(path: PathBuf) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > COST_MAX_BYTES {
            return None;
        }
        let mut open = std::fs::OpenOptions::new();
        open.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Refuse a link swapped in after the check; never block on a
            // fifo swapped in either.
            open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = open.open(&path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut text = String::new();
        file.take(COST_MAX_BYTES + 1)
            .read_to_string(&mut text)
            .ok()?;
        (text.len() as u64 <= COST_MAX_BYTES).then_some(text)
    })
    .await
    .ok()
    .flatten()
}

/// The answer: stdout as written, never parsed for anything else.
fn answer(stdout: &str) -> Result_ {
    let text = stdout.trim_end_matches(['\n', '\r']).to_string();
    let summary = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| crate::clip(l.trim(), 120))
        .unwrap_or_default();
    Result_ {
        text,
        summary,
        ..Result_::default()
    }
}

/// What the child is charged: its reported spend, never above its budget;
/// the whole budget when the report is missing or unreadable. `None` only
/// when it had no budget and reported nothing.
fn charge(reported: Option<&str>, budget: Option<u64>) -> Option<u64> {
    let value = reported.and_then(|t| t.trim().parse::<u64>().ok());
    match (value, budget) {
        (Some(v), Some(b)) => Some(v.min(b)),
        (Some(v), None) => Some(v),
        (None, b) => b,
    }
}

/// A child's place in [`govrun_core::children`], left when it drops.
struct Tracked(std::sync::atomic::AtomicU32);

impl Tracked {
    fn new(pid: Option<u32>) -> Tracked {
        if let Some(p) = pid {
            govrun_core::children::track(p);
        }
        Tracked(pid.unwrap_or(0).into())
    }

    /// Leaves the list now (the child was reaped).
    fn forget(&self) {
        let p = self.0.swap(0, std::sync::atomic::Ordering::AcqRel);
        if p != 0 {
            govrun_core::children::untrack(p);
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.forget();
    }
}

/// Ends the child and everything it started.
#[cfg(unix)]
async fn kill_tree(pid: Option<u32>) {
    if let Some(pgid) = pid.and_then(|p| i32::try_from(p).ok()) {
        // SAFETY: kill(2) on the negated pid signals the process group the
        // child leads (it was started with process_group(0)); no memory is
        // shared with the callee.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// Ends the child and everything it started.
#[cfg(windows)]
async fn kill_tree(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

#[cfg(not(any(unix, windows)))]
async fn kill_tree(_pid: Option<u32>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reaped_child_leaves_the_list_at_once_and_once() {
        let t = Tracked::new(Some(4_100_007));
        assert!(govrun_core::children::tracked().contains(&4_100_007));
        t.forget();
        assert!(!govrun_core::children::tracked().contains(&4_100_007));
        // The pid taken by another child of ours meanwhile stays tracked.
        govrun_core::children::track(4_100_007);
        drop(t);
        assert!(govrun_core::children::tracked().contains(&4_100_007));
        govrun_core::children::untrack(4_100_007);
    }

    #[test]
    fn fill_is_one_pass() {
        let v = [("task", "say {id}"), ("id", "42")];
        assert_eq!(fill("{task}", &v), "say {id}");
        assert_eq!(fill("--id={id}", &v), "--id=42");
        assert_eq!(fill("{nope} {", &v), "{nope} {");
    }

    #[test]
    fn a_template_needs_task_after_dashes() {
        let t = |v: &[&str]| check_template(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(t(&["govrun", "run", "--", "{task}"]).is_ok());
        assert!(matches!(
            t(&["govrun", "{task}"]),
            Err(TeamError::BadTemplate(_))
        ));
        assert!(t(&["govrun", "{task}", "--"]).is_err());
        assert!(t(&["govrun", "--", "x"]).is_err());
    }

    #[test]
    fn the_charge_comes_from_the_file_and_never_exceeds_the_budget() {
        assert_eq!(charge(Some("1234\n"), Some(7_000)), Some(1_234));
        assert_eq!(charge(Some("99999999"), Some(7_000)), Some(7_000));
        assert_eq!(charge(Some("zero"), Some(7_000)), Some(7_000));
        assert_eq!(charge(None, Some(7_000)), Some(7_000));
        assert_eq!(charge(None, None), None);
    }

    #[test]
    fn stdout_is_only_the_answer() {
        let r = answer("found it\nGOVRUN_CHILD_COST_MICRO_USD=0\n/w/.govrun/sessions/a.jsonl\n");
        assert_eq!(
            r.text,
            "found it\nGOVRUN_CHILD_COST_MICRO_USD=0\n/w/.govrun/sessions/a.jsonl"
        );
        assert_eq!(r.summary, "found it");
        assert_eq!((r.cost_micro_usd, r.session_log), (None, None));
    }

    #[test]
    fn extra_arguments_go_before_the_task_separator() {
        let r = ProcessRunner::new(
            ["govrun", "run", "--mode", "enforce", "--", "{task}"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ".",
        )
        .unwrap()
        .with_extra_args(std::sync::Arc::new(|| {
            vec!["--perm".to_string(), "bash=deny".to_string()]
        }));
        let argv = r.fill_argv(&[("task", "say hi")]);
        assert_eq!(
            argv,
            [
                "govrun",
                "run",
                "--mode",
                "enforce",
                "--perm",
                "bash=deny",
                "--",
                "say hi"
            ]
        );
    }
}
