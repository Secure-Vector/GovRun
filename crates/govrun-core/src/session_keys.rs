//! Keys pasted for this session (the "key needed" card): held in this
//! process's memory only, never written to disk and never put into the
//! process environment.
//!
//! The store is read in place of an unset environment variable where a
//! provider is built ([`env_var`]), and the scrubber
//! ([`crate::secrets::redact`]) redacts every value in it. Because nothing
//! here calls `std::env::set_var`, no child process inherits a pasted key:
//! not a `!command`, a sensor or a team member, and not a launched engine
//! either (an engine launch runs in its own process, whose store is empty,
//! and builds the child env from the environment only).
//!
//! The user's `[model] key_command` lands here too: registered with
//! [`set_command`], run at most once per process by [`resolve`] when
//! neither the environment nor a paste has the key, and its output stored
//! like a paste, so every rule above holds for it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

/// A pasted key on its way to the store: its `Debug` never shows the text.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SecretText(String);

impl SecretText {
    pub fn new(text: String) -> SecretText {
        SecretText(text)
    }

    /// The text, for the store only.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretText(hidden)")
    }
}

static STORE: LazyLock<RwLock<BTreeMap<String, String>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
/// Set once a key is stored, so the scrubber takes no lock until then.
static ANY: AtomicBool = AtomicBool::new(false);

/// The shortest value the scrubber redacts by its text: a shorter one
/// would redact ordinary words.
pub const MIN_REDACT_LEN: usize = 8;

/// A name a pasted key may be stored under: `^[A-Z_][A-Z0-9_]*_KEY$`, the
/// shape of every provider key variable (`ANTHROPIC_API_KEY`,
/// `DEEPSEEK_API_KEY`), so a paste can never stand in for `PATH` or any
/// other setting.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && name.ends_with("_KEY")
        && name.len() > "_KEY".len()
}

/// Stores `value` (trimmed) under `name` for this process. `false`, and
/// nothing stored, for a name that is not a key variable or a value shorter
/// than [`MIN_REDACT_LEN`] (so every stored value is one the scrubber
/// redacts).
pub fn set(name: &str, value: &SecretText) -> bool {
    let v = value.expose().trim();
    if !valid_name(name) || v.len() < MIN_REDACT_LEN {
        return false;
    }
    let Ok(mut m) = STORE.write() else {
        return false;
    };
    m.insert(name.to_string(), v.to_string());
    ANY.store(true, Ordering::Release);
    drop(m);
    if let Ok(mut c) = FROM_COMMAND.write() {
        c.remove(name);
    }
    true
}

/// The pasted value under `name`, if any.
pub fn get(name: &str) -> Option<String> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    STORE.read().ok()?.get(name).cloned()
}

/// Whether a key was pasted under `name`.
pub fn is_set(name: &str) -> bool {
    get(name).is_some()
}

/// Names whose pasted key wins over the environment's: the vendor
/// rejected the exported key and the card kept another for this session.
static OVER_ENV: LazyLock<RwLock<BTreeSet<String>>> =
    LazyLock::new(|| RwLock::new(BTreeSet::new()));

/// Stores `value` under `name` as [`set`] does, and makes it win over the
/// environment's value for this process (the exported key was rejected;
/// the environment itself is never changed).
pub fn set_over_env(name: &str, value: &SecretText) -> bool {
    if !set(name, value) {
        return false;
    }
    if let Ok(mut m) = OVER_ENV.write() {
        m.insert(name.to_string());
    }
    true
}

/// The pasted key under `name` when it wins over the environment's.
fn over_env(name: &str) -> Option<String> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    let over = OVER_ENV.read().is_ok_and(|m| m.contains(name));
    if over { get(name) } else { None }
}

/// A variable as a provider reads it: the environment's value when it is
/// set and not blank, else the key pasted for this session (a paste that
/// replaced a rejected exported key comes first, [`set_over_env`]).
pub fn env_var(name: &str) -> Option<String> {
    if let Some(v) = over_env(name) {
        return Some(v);
    }
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| get(name))
}

/// Every pasted (name, value) in this process (the setup card reads the
/// names to say a key was kept; nothing passes the values to a child).
pub fn pairs() -> Vec<(String, String)> {
    if !ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let from_command = FROM_COMMAND.read().map(|m| m.clone()).unwrap_or_default();
    STORE
        .read()
        .map(|m| {
            m.iter()
                .filter(|(k, _)| !from_command.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The pasted values long enough to redact by their text, longest first
/// (so a value inside another is never left half shown).
pub fn values() -> Vec<String> {
    if !ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut v: Vec<String> = STORE
        .read()
        .map(|m| {
            m.values()
                .filter(|v| v.len() >= MIN_REDACT_LEN)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|s| std::cmp::Reverse(s.len()));
    v.dedup();
    v
}

/// Names whose stored value came from a `key_command` (not a paste).
static FROM_COMMAND: LazyLock<RwLock<BTreeSet<String>>> =
    LazyLock::new(|| RwLock::new(BTreeSet::new()));

/// Stores `value` under `name` as [`set`] does, marked as printed by the
/// user's `key_command` (the audit names that source; a later paste
/// replaces it and the mark).
fn set_from_command(name: &str, value: &SecretText) -> bool {
    if !set(name, value) {
        return false;
    }
    if let Ok(mut m) = FROM_COMMAND.write() {
        m.insert(name.to_string());
    }
    true
}

/// Where the key a provider reads under `name` comes from, as the audit
/// words it: `key: env`, `key: session` (pasted on the card) or
/// `key: key_command`. `None` when there is no key.
pub fn source(name: &str) -> Option<&'static str> {
    if over_env(name).is_some() {
        return Some("key: session");
    }
    if std::env::var(name).is_ok_and(|v| !v.trim().is_empty()) {
        return Some("key: env");
    }
    get(name)?;
    let from_command = FROM_COMMAND
        .read()
        .map(|m| m.contains(name))
        .unwrap_or(false);
    Some(if from_command {
        "key: key_command"
    } else {
        "key: session"
    })
}

/// What happened to the `key_command` registered for a variable.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Not run yet (or to run again after an explicit pick).
    Pending,
    /// Ran and gave a key (now in the store).
    Done,
    /// Ran and gave none: the line the key card shows.
    Failed(String),
}

/// A registered command and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    command: String,
    state: State,
}

static COMMANDS: LazyLock<Mutex<BTreeMap<String, Entry>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));
/// Held while a `key_command` runs, so two callers never run it twice.
static RUNNING: Mutex<()> = Mutex::new(());

/// How long a `key_command` may run before it is killed: room for a
/// keychain or password manager approval prompt.
pub const KEY_COMMAND_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(20)
};

/// Registers the user's `key_command` for the key variable `name`: run at
/// most once in this process (again only after [`retry`]), the first time
/// [`resolve`] finds neither the environment variable nor a pasted key.
/// The same command keeps its outcome; a different one replaces it and
/// waits to run. `false` for a name that is not a key variable or a blank
/// command.
pub fn set_command(name: &str, command: &str) -> bool {
    let command = command.trim();
    if !valid_name(name) || command.is_empty() {
        return false;
    }
    let Ok(mut m) = COMMANDS.lock() else {
        return false;
    };
    if m.get(name).is_none_or(|e| e.command != command) {
        m.insert(
            name.to_string(),
            Entry {
                command: command.to_string(),
                state: State::Pending,
            },
        );
    }
    true
}

/// Whether a `key_command` is registered for `name` (run or not).
pub fn has_command(name: &str) -> bool {
    COMMANDS
        .lock()
        .map(|m| m.contains_key(name))
        .unwrap_or(false)
}

/// Whether the `key_command` for `name` waits to run.
pub fn is_pending(name: &str) -> bool {
    COMMANDS
        .lock()
        .map(|m| m.get(name).is_some_and(|e| e.state == State::Pending))
        .unwrap_or(false)
}

/// An explicit pick: a `key_command` that gave no key for `name` runs
/// again on the next [`resolve`].
pub fn retry(name: &str) {
    if let Ok(mut m) = COMMANDS.lock()
        && let Some(e) = m.get_mut(name)
        && matches!(e.state, State::Failed(_))
    {
        e.state = State::Pending;
    }
}

/// Why the `key_command` for `name` gave no key, once it ran and failed:
/// `key_command gave no key (exit 3)`. Never its output.
pub fn command_error(name: &str) -> Option<String> {
    match &COMMANDS.lock().ok()?.get(name)?.state {
        State::Failed(why) => Some(why.clone()),
        _ => None,
    }
}

/// The key a provider reads under `name`: the environment variable, else
/// the key pasted for this session, else what the registered
/// `key_command` prints (run once, then kept in the store like a paste:
/// memory only, redacted, never in a child's environment).
pub fn resolve(name: &str) -> Option<String> {
    resolve_with(name, &|k| std::env::var(k).ok())
}

/// [`resolve`] reading the environment through `env`.
pub fn resolve_with(name: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(v) = over_env(name) {
        return Some(v);
    }
    if let Some(v) = env(name).filter(|v| !v.trim().is_empty()) {
        return Some(v);
    }
    if let Some(v) = get(name) {
        return Some(v);
    }
    // Only a name with a command waiting to run takes the run lock: every
    // other variable (`OPENAI_BASE_URL`, ...) never waits on a command.
    if !is_pending(name) {
        return None;
    }
    let _running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    // Another caller may have run it while this one waited.
    if let Some(v) = get(name) {
        return Some(v);
    }
    let command = match COMMANDS.lock().ok()?.get(name) {
        Some(Entry {
            command,
            state: State::Pending,
        }) => command.clone(),
        _ => return None,
    };
    let state = match run_key_command(&command, KEY_COMMAND_TIMEOUT) {
        Ok(key) if set_from_command(name, &key) => State::Done,
        Ok(_) => State::Failed(no_key("exit 0")),
        Err(why) => State::Failed(why),
    };
    if let Ok(mut m) = COMMANDS.lock()
        && let Some(e) = m.get_mut(name)
        && e.command == command
    {
        e.state = state;
    }
    get(name)
}

fn no_key(why: &str) -> String {
    format!("key_command gave no key ({why})")
}

/// Runs `command` through the platform shell (`sh -c`, `cmd /C` on
/// Windows) with this process's environment as it is, stdin closed,
/// stderr discarded, killed (its whole process group on Unix) after
/// `cap`. The key is stdout's first line, trimmed. An empty one, a
/// non-zero exit or the time running out is an error that names the exit
/// code, never the output.
pub fn run_key_command(command: &str, cap: Duration) -> Result<SecretText, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let spawned = {
        let _spawning = crate::spawnlock::spawning();
        c.spawn()
    };
    let mut child = spawned.map_err(|_| no_key("could not start"))?;
    // Read stdout on its own thread (capped), so a child that fills the
    // pipe never blocks, and a grandchild holding it open never holds us
    // past the cap.
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.take(64 * 1024).read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    }
    let deadline = Instant::now() + cap;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let Some(status) = status else {
        kill_tree(&mut child);
        let _ = child.wait();
        return Err(no_key(&format!("timed out after {} s", cap.as_secs())));
    };
    let left = deadline.saturating_duration_since(Instant::now());
    let out = rx
        .recv_timeout(left.max(Duration::from_millis(100)))
        .unwrap_or_default();
    let exit = status
        .code()
        .map_or_else(|| "exit signal".to_string(), |n| format!("exit {n}"));
    if !status.success() {
        return Err(no_key(&exit));
    }
    let text = String::from_utf8(out).map_err(|_| no_key(&exit))?;
    let line = text.trim().lines().next().unwrap_or("").trim().to_string();
    if line.is_empty() {
        return Err(no_key(&exit));
    }
    Ok(SecretText::new(line))
}

/// Kills a timed-out `key_command`: its process group on Unix (it was
/// started as the group's leader), the child itself elsewhere.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: killpg only sends a signal, to the group this child
        // leads (spawned with process_group(0)).
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    // Names unique to these tests: the store is the process's.
    #[test]
    fn a_stored_key_is_read_in_place_of_an_unset_variable_and_never_shown() {
        let key = SecretText::new("  sk-test-SENTINEL-93-core  ".to_string());
        assert_eq!(format!("{key:?}"), "SecretText(hidden)");
        assert!(!set("PATH", &key), "only *_KEY names");
        assert!(!set("GOVRUN_T93_CORE_KEY", &SecretText::new(" ".into())));
        // Shorter than the scrubber redacts: refused, nothing stored.
        assert!(!set(
            "GOVRUN_T93_CORE_KEY",
            &SecretText::new(" 1234567 ".into())
        ));
        assert!(env_var("GOVRUN_T93_CORE_KEY").is_none());
        assert!(env_var("GOVRUN_T93_CORE_KEY").is_none());
        assert!(set("GOVRUN_T93_CORE_KEY", &key));
        assert_eq!(
            env_var("GOVRUN_T93_CORE_KEY").as_deref(),
            Some("sk-test-SENTINEL-93-core")
        );
        assert!(
            std::env::var("GOVRUN_T93_CORE_KEY").is_err(),
            "never set_var"
        );
        assert!(values().iter().any(|v| v == "sk-test-SENTINEL-93-core"));
        assert!(pairs().iter().any(|(k, _)| k == "GOVRUN_T93_CORE_KEY"));
    }
    #[cfg(unix)]
    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[cfg(unix)]
    #[test]
    fn key_command_runs_once_and_stores_the_key() {
        const VAR: &str = "GOVRUN_T94_ONCE_KEY";
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("runs");
        let cmd = format!(
            "echo x >> '{}'; printf 'sk-test-SENTINEL-94\\nsecond line'",
            count.display()
        );
        assert!(!set_command("PATH", &cmd), "only *_KEY names");
        assert!(set_command(VAR, &cmd));
        assert!(has_command(VAR));
        assert_eq!(
            resolve_with(VAR, &no_env).as_deref(),
            Some("sk-test-SENTINEL-94")
        );
        assert_eq!(
            resolve_with(VAR, &no_env).as_deref(),
            Some("sk-test-SENTINEL-94")
        );
        let runs = std::fs::read_to_string(&count).unwrap();
        assert_eq!(runs.lines().count(), 1, "run once per process");
        assert_eq!(source(VAR), Some("key: key_command"));
        assert!(values().iter().any(|v| v == "sk-test-SENTINEL-94"));
        assert!(
            pairs().iter().all(|(k, _)| k != VAR),
            "pairs are pasted keys only"
        );
        assert!(std::env::var(VAR).is_err(), "never set_var");
        assert!(command_error(VAR).is_none());
    }

    /// A key kept on the card after the vendor rejected the exported one
    /// wins over the environment for this process; the environment is
    /// never changed.
    #[test]
    fn a_replacement_for_a_rejected_env_key_wins_over_the_env() {
        const VAR: &str = "GOVRUN_KEYCHECK_OVER_KEY";
        let env = |k: &str| (k == VAR).then(|| "sk-test-from-env-rejected".to_string());
        assert!(set(VAR, &SecretText::new("sk-test-plain-paste".into())));
        assert_eq!(
            resolve_with(VAR, &env).as_deref(),
            Some("sk-test-from-env-rejected"),
            "a plain paste never beats the environment"
        );
        assert!(!set_over_env(
            "PATH",
            &SecretText::new("sk-test-nope-nope".into())
        ));
        assert!(set_over_env(
            VAR,
            &SecretText::new("sk-test-replacement".into())
        ));
        assert_eq!(
            resolve_with(VAR, &env).as_deref(),
            Some("sk-test-replacement")
        );
        assert_eq!(env_var(VAR).as_deref(), Some("sk-test-replacement"));
        assert_eq!(source(VAR), Some("key: session"));
        assert!(std::env::var(VAR).is_err(), "never in the environment");
    }

    #[cfg(unix)]
    #[test]
    fn env_beats_session_beats_key_command() {
        const VAR: &str = "GOVRUN_T94_ORDER_KEY";
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("runs");
        let cmd = format!(
            "echo x >> '{}'; printf sk-test-from-command",
            count.display()
        );
        assert!(set_command(VAR, &cmd));
        let env = |k: &str| (k == VAR).then(|| "sk-test-from-env".to_string());
        assert_eq!(resolve_with(VAR, &env).as_deref(), Some("sk-test-from-env"));
        assert!(!count.exists(), "the environment wins: no run");
        assert!(set(VAR, &SecretText::new("sk-test-from-paste".into())));
        assert_eq!(
            resolve_with(VAR, &no_env).as_deref(),
            Some("sk-test-from-paste")
        );
        assert!(!count.exists(), "a pasted key wins: no run");
        assert_eq!(source(VAR), Some("key: session"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_key_command_shows_exit_code_not_output() {
        const VAR: &str = "GOVRUN_T94_FAIL_KEY";
        assert!(set_command(VAR, "printf sk-leak-94-output; exit 3"));
        assert!(resolve_with(VAR, &no_env).is_none());
        let why = command_error(VAR).unwrap();
        assert_eq!(why, "key_command gave no key (exit 3)");
        assert!(!why.contains("sk-leak"));
        assert!(get(VAR).is_none());
        assert!(source(VAR).is_none());
        // Empty output is no key either.
        assert_eq!(
            run_key_command("true", KEY_COMMAND_TIMEOUT).unwrap_err(),
            "key_command gave no key (exit 0)"
        );
        // Shorter than a key: refused like a short paste.
        assert!(set_command("GOVRUN_T94_SHORT_KEY", "printf abc"));
        assert!(resolve_with("GOVRUN_T94_SHORT_KEY", &no_env).is_none());
        assert_eq!(
            command_error("GOVRUN_T94_SHORT_KEY").as_deref(),
            Some("key_command gave no key (exit 0)")
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_command_timeout_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("sleep.pid");
        let started = Instant::now();
        // The shell waits on a background `sleep`: only a kill of the whole
        // process group ends that child too.
        let cmd = format!(
            "printf sk-test-late-key; sleep 60 & echo $! > '{}'; wait",
            pid_file.display()
        );
        let err = run_key_command(&cmd, KEY_COMMAND_TIMEOUT).unwrap_err();
        assert_eq!(err, "key_command gave no key (timed out after 1 s)");
        // Killed at the 1 s cap, not after the child's 60 s; loose for a
        // loaded host.
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "killed at the cap: {:?}",
            started.elapsed()
        );
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let pid = pid.trim().to_string();
        assert!(!pid.is_empty());
        // Gone (reaped by init within moments of the group kill).
        let alive = || {
            std::process::Command::new("kill")
                .args(["-0", &pid])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let until = Instant::now() + Duration::from_secs(3);
        while alive() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(), "the sleep child {pid} outlived the group kill");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_key_command_runs_again_after_retry_and_a_changed_command_replaces_it() {
        const VAR: &str = "GOVRUN_T94_RETRY_KEY";
        assert!(set_command(VAR, "exit 4"));
        assert!(resolve_with(VAR, &no_env).is_none());
        assert_eq!(
            command_error(VAR).as_deref(),
            Some("key_command gave no key (exit 4)")
        );
        assert!(!is_pending(VAR), "no run again on its own");
        // The same command keeps its outcome.
        assert!(set_command(VAR, "exit 4"));
        assert!(!is_pending(VAR));
        retry(VAR);
        assert!(is_pending(VAR));
        assert!(resolve_with(VAR, &no_env).is_none());
        // A different command replaces it and runs.
        assert!(set_command(VAR, "printf sk-test-retry-94"));
        assert!(is_pending(VAR));
        assert_eq!(
            resolve_with(VAR, &no_env).as_deref(),
            Some("sk-test-retry-94")
        );
        // A name with no command never waits on the run lock.
        assert!(!is_pending("GOVRUN_T94_NONE_KEY"));
        assert!(resolve_with("OPENAI_BASE_URL", &no_env).is_none());
    }
}
