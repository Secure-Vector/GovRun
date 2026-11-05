//! Detection and launching of installed coding harnesses.

pub mod console_close;
pub mod launch;
pub mod pty;
pub mod relay;
pub mod screens;
pub mod window;
pub mod wiring;

pub use launch::{FORBIDDEN_ARGS, Launch, LaunchRequest, build_launch, child_env};
pub use pty::{exit_code, run_launch, run_launch_with, spawn_in_pty};
pub use relay::{
    HookInput, NoVerdicts, VerdictSource, guard_plugin_present, relay, relay_to_audit,
};
pub use wiring::UserConfigSources;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use govrun_core::EngineId;

/// A launched engine that govrun found on PATH.
#[derive(Debug, Clone)]
pub struct Detected {
    pub id: EngineId,
    pub path: PathBuf,
    pub version: Option<String>,
}

/// A harness that govrun can detect and, in a later task, launch.
pub trait LaunchedEngine {
    fn id(&self) -> EngineId;
    fn binary_names(&self) -> &[&str];
    fn detect(&self) -> Option<Detected>;
    fn supports_model(&self, model: &str) -> bool;
}

/// Searches PATH for the first binary name in `names`, returning its full path.
fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    find_in_path(&std::env::var_os("PATH")?, names)
}

/// Searches the directories in `path_var` for the first name in `names`.
/// Entries that are not absolute (empty, `.`, or relative) are skipped, so
/// a binary in the current directory is never picked up; the result is
/// always an absolute path.
fn find_in_path(path_var: &std::ffi::OsStr, names: &[&str]) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_var) {
        if !dir.is_absolute() {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_absolute() && candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Finds the executable for an engine named `names` on PATH.
#[cfg(unix)]
fn find_engine(names: &[&str]) -> Option<PathBuf> {
    find_on_path(names)
}

/// On Windows: a native `<name>.exe` first, else an npm `<name>.cmd` shim
/// whose JS entry and `node.exe` both resolve (see [`launch`]).
#[cfg(not(unix))]
fn find_engine(names: &[&str]) -> Option<PathBuf> {
    let with = |ext: &str| {
        names
            .iter()
            .map(|n| format!("{n}.{ext}"))
            .collect::<Vec<_>>()
    };
    let exe = with("exe");
    if let Some(p) = find_on_path(&exe.iter().map(String::as_str).collect::<Vec<_>>()) {
        return Some(p);
    }
    let cmd = with("cmd");
    let shim = find_on_path(&cmd.iter().map(String::as_str).collect::<Vec<_>>())?;
    launch::shim_executor(&shim).map(|_| shim)
}

/// The command that runs `bin` directly; an npm `.cmd` shim runs as
/// `node.exe <script>`, never through `cmd.exe`.
#[cfg(unix)]
fn engine_command(bin: &Path) -> Option<Command> {
    Some(Command::new(bin))
}

#[cfg(not(unix))]
fn engine_command(bin: &Path) -> Option<Command> {
    if bin
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd"))
    {
        let (node, script) = launch::shim_executor(bin)?;
        let mut c = Command::new(node);
        c.arg(script);
        return Some(c);
    }
    Some(Command::new(bin))
}

/// How long a version probe's output may take to arrive after it exited.
const PROBE_READ: Duration = Duration::from_millis(500);

/// Reads `pipe` to its end on a helper thread, giving up after `bound`
/// (the helper is left to finish on its own).
fn read_bounded(pipe: Option<impl std::io::Read + Send + 'static>, bound: Duration) -> String {
    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    rx.recv_timeout(bound)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// Runs `<bin> --version` with a 3-second timeout, returning the first line
/// of stdout or stderr on success.
fn probe_version(bin: &Path) -> Option<String> {
    let mut child = engine_command(bin)?
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let start = Instant::now();
    let timeout = Duration::from_secs(3);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break None,
        }
    };

    status?;
    // Read what it printed, but never wait on the pipes past a short
    // bound: a helper process the engine left behind can hold them open
    // long after `--version` itself exited, and `doctor` must not wait
    // for it.
    let stdout = read_bounded(child.stdout.take(), PROBE_READ);
    let stderr = read_bounded(child.stderr.take(), PROBE_READ);
    stdout
        .lines()
        .next()
        .or_else(|| stderr.lines().next())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn detect_engine(id: EngineId, binary_names: &[&str]) -> Option<Detected> {
    let path = find_engine(binary_names)?;
    let version = probe_version(&path);
    Some(Detected { id, path, version })
}

pub struct ClaudeCode;
pub struct Codex;
pub struct Gemini;
pub struct OpenCode;

impl LaunchedEngine for ClaudeCode {
    fn id(&self) -> EngineId {
        EngineId::ClaudeCode
    }

    fn binary_names(&self) -> &[&str] {
        &["claude"]
    }

    fn detect(&self) -> Option<Detected> {
        detect_engine(self.id(), self.binary_names())
    }

    fn supports_model(&self, model: &str) -> bool {
        model.starts_with("claude")
    }
}

impl LaunchedEngine for Codex {
    fn id(&self) -> EngineId {
        EngineId::Codex
    }

    fn binary_names(&self) -> &[&str] {
        &["codex"]
    }

    fn detect(&self) -> Option<Detected> {
        detect_engine(self.id(), self.binary_names())
    }

    fn supports_model(&self, model: &str) -> bool {
        if model.starts_with("gpt") {
            return true;
        }
        if let Some(rest) = model.strip_prefix('o') {
            return rest.chars().next().is_some_and(|c| c.is_ascii_digit());
        }
        false
    }
}

impl LaunchedEngine for Gemini {
    fn id(&self) -> EngineId {
        EngineId::Gemini
    }

    fn binary_names(&self) -> &[&str] {
        &["gemini"]
    }

    fn detect(&self) -> Option<Detected> {
        detect_engine(self.id(), self.binary_names())
    }

    fn supports_model(&self, model: &str) -> bool {
        model.starts_with("gemini")
    }
}

impl LaunchedEngine for OpenCode {
    fn id(&self) -> EngineId {
        EngineId::OpenCode
    }

    fn binary_names(&self) -> &[&str] {
        &["opencode"]
    }

    fn detect(&self) -> Option<Detected> {
        detect_engine(self.id(), self.binary_names())
    }

    fn supports_model(&self, _model: &str) -> bool {
        true
    }
}

/// All known launched engines, in priority order.
pub fn all() -> Vec<Box<dyn LaunchedEngine>> {
    vec![
        Box::new(ClaudeCode),
        Box::new(Codex),
        Box::new(Gemini),
        Box::new(OpenCode),
    ]
}

/// Detects every known launched engine present on PATH.
pub fn detect_all() -> Vec<Detected> {
    all().iter().filter_map(|e| e.detect()).collect()
}

/// Pure selection logic: the first detected engine (in `detected`'s order)
/// that supports `model`.
pub fn pick(detected: &[Detected], model: &str) -> Option<Detected> {
    let engines = all();
    detected
        .iter()
        .find(|d| {
            engines
                .iter()
                .find(|e| e.id() == d.id)
                .is_some_and(|e| e.supports_model(model))
        })
        .cloned()
}

/// Detects installed engines and picks the first one (claude-code, codex,
/// gemini, opencode) that supports `model`.
pub fn pick_for_model(model: &str) -> Option<Detected> {
    let detected = detect_all();
    // Order detected by the canonical priority order, not discovery order.
    let mut ordered = Vec::new();
    for engine in all() {
        if let Some(d) = detected.iter().find(|d| d.id == engine.id()) {
            ordered.push(d.clone());
        }
    }
    pick(&ordered, model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_search_skips_relative_and_empty_entries() {
        // A binary in the current directory, reachable through an empty
        // PATH entry (a trailing separator), `.`, or a relative entry.
        let name = format!("govrun-path-test-{}", std::process::id());
        let cwd_bin = std::env::current_dir().unwrap().join(&name);
        std::fs::write(&cwd_bin, "").unwrap();
        let abs = tempfile::tempdir().unwrap();
        let sep = if cfg!(windows) { ";" } else { ":" };
        let var = format!("{}{sep}{sep}.{sep}rel{sep}", abs.path().display());
        let found = find_in_path(std::ffi::OsStr::new(&var), &[&name]);
        std::fs::remove_file(&cwd_bin).unwrap();
        assert_eq!(found, None);

        // The same name in an absolute entry is found, as an absolute path.
        std::fs::write(abs.path().join(&name), "").unwrap();
        let found = find_in_path(std::ffi::OsStr::new(&var), &[&name]).unwrap();
        assert!(found.is_absolute());
        assert_eq!(found, abs.path().join(&name));
    }

    #[test]
    fn claude_code_supports_claude_models() {
        assert!(ClaudeCode.supports_model("claude-sonnet-5"));
        assert!(!ClaudeCode.supports_model("gpt-4"));
    }

    #[test]
    fn codex_supports_gpt_and_o_number_models() {
        assert!(Codex.supports_model("gpt-4"));
        assert!(Codex.supports_model("o1"));
        assert!(Codex.supports_model("o3"));
        assert!(!Codex.supports_model("opencode-anything"));
        assert!(!Codex.supports_model("claude"));
    }

    #[test]
    fn gemini_supports_gemini_models() {
        assert!(Gemini.supports_model("gemini-2.0"));
        assert!(!Gemini.supports_model("claude"));
    }

    #[test]
    fn opencode_supports_any_model() {
        assert!(OpenCode.supports_model("anything-at-all"));
    }

    fn detected(id: EngineId) -> Detected {
        Detected {
            id,
            path: PathBuf::from(format!("/usr/bin/{}", id.as_str())),
            version: None,
        }
    }

    #[test]
    fn pick_returns_first_detected_engine_supporting_the_model() {
        let list = vec![detected(EngineId::Codex), detected(EngineId::ClaudeCode)];
        let picked = pick(&list, "claude-sonnet-5").expect("should pick claude-code");
        assert_eq!(picked.id, EngineId::ClaudeCode);
    }

    #[test]
    fn pick_falls_back_to_opencode_for_unknown_models() {
        let list = vec![detected(EngineId::Codex), detected(EngineId::OpenCode)];
        let picked = pick(&list, "some-weird-model").expect("should pick opencode");
        assert_eq!(picked.id, EngineId::OpenCode);
    }

    #[test]
    fn pick_returns_none_when_nothing_supports_the_model() {
        let list = vec![detected(EngineId::Codex)];
        assert!(pick(&list, "claude-sonnet-5").is_none());
    }
}

/// True when the user's own SecureVector Guard plugin governs the launched
/// engine, so govrun only observes: the launcher's `GOVRUN_TASK_GUARD`, or,
/// for an engine without it (Claude Code reads the user's settings in the
/// relay), the same settings check the relay makes.
pub fn launch_guarded(launch: &Launch) -> bool {
    match launch.env.iter().find(|(k, _)| k == "GOVRUN_TASK_GUARD") {
        Some((_, v)) => v == "1",
        None => relay::guard_plugin_present(),
    }
}

/// True when a process with `pid` is still running. A process this user
/// may not signal still counts as alive. `None` means the answer is
/// unknown on this platform.
pub fn process_alive(pid: u32) -> Option<bool> {
    if pid == std::process::id() {
        return Some(true);
    }
    #[cfg(unix)]
    {
        let pid = i32::try_from(pid).ok()?;
        // SAFETY: signal 0 checks for the process without sending anything.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == 0 {
            return Some(true);
        }
        let err = std::io::Error::last_os_error();
        Some(err.raw_os_error() == Some(libc::EPERM))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: a query-only handle that is closed before returning.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                let err = std::io::Error::last_os_error();
                // Access denied means the process exists.
                return Some(err.raw_os_error() == Some(5));
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            Some(ok && code == STILL_ACTIVE as u32)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

#[cfg(test)]
mod liveness_tests {
    #[test]
    fn our_own_process_is_alive_and_a_dead_pid_is_not() {
        assert_eq!(super::process_alive(std::process::id()), Some(true));
        // Spawn a child, wait for it, then its pid is gone (or reused, which
        // is why this checks only for the common case right after exit).
        let child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                vec!["/c", "exit"]
            } else {
                vec![]
            })
            .spawn();
        if let Ok(mut c) = child {
            let pid = c.id();
            let _ = c.wait();
            assert_eq!(super::process_alive(pid), Some(false));
        }
    }
}

#[cfg(all(test, unix))]
mod probe_tests {
    use super::*;

    #[test]
    fn a_pipe_held_open_by_a_leftover_process_does_not_block() {
        // `sh` prints and exits, leaving `sleep` holding stdout open.
        let mut child = Command::new("sh")
            .args(["-c", "echo v1.2.3; sleep 5 &"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("sh");
        let _ = child.wait();
        let start = Instant::now();
        let out = read_bounded(child.stdout.take(), Duration::from_millis(300));
        assert!(start.elapsed() < Duration::from_secs(2), "bounded");
        assert!(out.is_empty() || out.starts_with("v1.2.3"));
    }
}
