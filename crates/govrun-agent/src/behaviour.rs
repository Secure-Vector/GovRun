//! The behaviour rules' triggers on the agent's side (see
//! [`govrun_govern::behaviour`] for the table and the settings). Each
//! trigger is a fixed test on a tool call, an edit, or the shape of a turn;
//! no model judges it. The loop asks [`State::before`] before a call is
//! gated, [`State::after`] once it ran, and [`State::turn_end`] when the
//! turn ends; the response comes from the settings.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub use govrun_govern::behaviour::{Hit, Response, Rule, Settings};
use serde_json::Value;

/// More distinct files than this edited in one turn: `scope-creep`.
pub const SCOPE_FILES: usize = 12;
/// After this many files, an edit outside the folders the task named.
pub const SCOPE_NAMED_AFTER: usize = 8;
/// A file this long or longer can be rewritten whole (`whole-rewrite`).
pub const REWRITE_MIN_LINES: usize = 200;
/// The share of its lines an edit may replace before it asks.
pub const REWRITE_SHARE: f64 = 0.8;
/// Paths that do not exist, in one turn, before `phantom-path` stops it.
pub const PHANTOM_MISSES: usize = 3;
/// Failures of one command (spacing and flags aside) before `retry-storm`.
pub const RETRY_FAILS: u32 = 5;
/// `ask_user` calls in a row that trip `ask-storm`.
pub const ASK_STORM: u32 = 3;
/// Facts saved with `remember` in one session before `memory-storm` notes.
pub const MEMORY_NOTE: u32 = 10;
/// Facts saved in one session at which `memory-storm` stops the turn (the
/// tool refuses the next).
pub const MEMORY_STOP: u32 = crate::remember_tool::SESSION_MAX;
/// Turns in a row with no tool call and no file change (`no-progress`).
pub const EMPTY_TURNS: u32 = 3;
/// `sleep` longer than this many seconds (`sleep-loop`).
pub const SLEEP_MAX_SECS: f64 = 60.0;
/// The largest file a trigger reads to compare an edit against.
const READ_MAX: u64 = 4 * 1024 * 1024;

/// The muted line and the model's line for `no-evidence`.
pub const NO_EVIDENCE_NOTE: &str = "no test or build ran this turn";

/// A rule that triggered, with its evidence (the file, the command, the
/// count). Never the secret itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub rule: Rule,
    pub evidence: String,
}

/// [`Rule::InjectionText`] on a tool's result `text`: the phrase it
/// carries, named with the tool. Only ever given a tool's output.
pub fn injection(tool: &str, text: &str) -> Option<Trigger> {
    govrun_govern::behaviour::injection_phrase(text)
        .map(|p| trig(Rule::InjectionText, format!("{tool} returned \"{p}\"")))
}

fn trig(rule: Rule, evidence: impl Into<String>) -> Trigger {
    Trigger {
        rule,
        evidence: evidence.into(),
    }
}

/// The session's behaviour state: what the triggers count.
#[derive(Debug, Default)]
pub struct State {
    /// The session's first task text.
    first_task: Option<String>,
    /// The current turn's text (the user's line, a goal's continuation).
    task: String,
    // ---- this turn ----
    turn_files: Vec<String>,
    scope_asked: bool,
    missing: Vec<String>,
    fails: HashMap<String, u32>,
    /// `ask_user` calls in a row this turn, with no other call between.
    asks_in_row: u32,
    /// A shell command ran to an exit code this turn.
    pub ran: bool,
    /// `goal_done` evidence given this turn.
    claims: Vec<String>,
    // ---- the session ----
    /// Each file's content hashes, newest last (at most four).
    states: HashMap<String, Vec<u64>>,
    empty_turns: u32,
    /// Notes waiting for the loop to give the model and the transcript.
    pub pending: Vec<(Rule, String)>,
    /// A rule that ends the turn after the current call.
    pub stop: Option<(Rule, String)>,
    /// Triggers today, per rule, for `/behaviour`.
    pub counts: HashMap<Rule, u32>,
    /// Facts the agent saved with `remember` this session.
    pub remembered: u32,
}

impl State {
    /// A turn starts with `text`.
    pub fn begin_turn(&mut self, text: &str) {
        if self.first_task.is_none() {
            self.first_task = Some(text.to_string());
        }
        self.task = text.to_string();
        self.turn_files.clear();
        self.scope_asked = false;
        self.missing.clear();
        self.fails.clear();
        self.asks_in_row = 0;
        self.ran = false;
        self.claims.clear();
        self.pending.clear();
        self.stop = None;
    }

    fn task_text(&self) -> String {
        format!(
            "{}\n{}",
            self.first_task.as_deref().unwrap_or_default(),
            self.task
        )
    }

    /// The triggers on a call before the gate sees it. `path` is the
    /// call's fenced target (edit, write, read, grep), `ws` the workspace.
    pub fn before(
        &mut self,
        tool: &str,
        input: &Value,
        path: Option<&Path>,
        ws: &Path,
    ) -> Vec<Trigger> {
        let mut out = Vec::new();
        let task = self.task_text();
        match tool {
            // A job's start runs a bash command: the same rules read it,
            // except `sleep-loop`, which guards a turn waiting on a shell;
            // a job runs beside the turn and is meant to keep going.
            "bash" | "job" | "test" => {
                let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
                out.extend(
                    bash_triggers(cmd, &task)
                        .into_iter()
                        .filter(|t| tool != "job" || t.rule != Rule::SleepLoop)
                        .filter(|t| !scratch_test(t, ws)),
                );
            }
            "edit" | "write" => {
                let Some(path) = path else { return out };
                let before = read_small(path);
                let after = match tool {
                    "write" => input
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    _ => before.as_deref().and_then(|b| applied_edit(b, input)),
                };
                out.extend(self.file_triggers(tool, input, path, before, after, ws, &task));
            }
            "patch" => {
                // Called without the fenced targets: each entry's path as
                // written, under the workspace.
                let targets: Vec<Option<PathBuf>> = input
                    .get("edits")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|e| e.get("path").and_then(Value::as_str).map(|p| ws.join(p)))
                    .collect();
                out.extend(self.before_patch(input, &targets, ws));
            }
            "goal_done" => {
                self.claims.push(str_field(input, "evidence").to_string());
            }
            _ => {}
        }
        out
    }

    /// The triggers on a `patch` before the gate sees it. `targets` are
    /// each entry's fenced path, in entry order (`None`: not resolved).
    /// Each entry is judged as the edit or write it stands for, on the file
    /// as the entries before it left it; `secret-write` and `whole-rewrite`
    /// compare each whole file before and after the patch once. A rule hit
    /// on several files is one trigger naming the count.
    pub fn before_patch(
        &mut self,
        input: &Value,
        targets: &[Option<PathBuf>],
        ws: &Path,
    ) -> Vec<Trigger> {
        let task = self.task_text();
        let entries = input.get("edits").and_then(Value::as_array);
        // Per file: the text before the patch and as the entries leave it.
        let mut files: Vec<(PathBuf, Option<String>, Option<String>)> = Vec::new();
        let mut hits: Vec<(Rule, Vec<String>, String)> = Vec::new();
        let mut note =
            |rule: Rule, rel: &str, evidence: String| match hits.iter_mut().find(|h| h.0 == rule) {
                Some(h) => {
                    if !h.1.iter().any(|f| f == rel) {
                        h.1.push(rel.to_string());
                    }
                }
                None => hits.push((rule, vec![rel.to_string()], evidence)),
            };
        for (e, target) in entries.into_iter().flatten().zip(targets) {
            let Some(path) = target else { continue };
            let at = match files.iter().position(|f| f.0 == *path) {
                Some(at) => at,
                None => {
                    let text = read_small(path);
                    files.push((path.clone(), text.clone(), text));
                    files.len() - 1
                }
            };
            let before = files[at].2.clone();
            let (kind, after) = if e.get("old").is_some() {
                ("edit", before.as_deref().and_then(|b| applied_edit(b, e)))
            } else if e.get("content").is_some() {
                (
                    "write",
                    e.get("content").and_then(Value::as_str).map(str::to_string),
                )
            } else {
                ("write", None)
            };
            let rel = rel(ws, path);
            for t in self.file_triggers(kind, e, path, before, after.clone(), ws, &task) {
                // Judged on the whole file below.
                if !matches!(t.rule, Rule::SecretWrite | Rule::WholeRewrite) {
                    note(t.rule, &rel, t.evidence);
                }
            }
            if kind == "edit" && after.is_none() {
                continue;
            }
            files[at].2 = after;
        }
        for (path, first, last) in &files {
            let rel = rel(ws, path);
            let added = secrets_in(last.as_deref().unwrap_or_default());
            if added > secrets_in(first.as_deref().unwrap_or_default()) {
                note(
                    Rule::SecretWrite,
                    &rel,
                    format!("{rel}: writes a secret-shaped string"),
                );
            }
            if let Some(b) = first.as_deref()
                && let Some(share) = rewrite_share(b, "write", &Value::Null, last.as_deref())
            {
                note(
                    Rule::WholeRewrite,
                    &rel,
                    format!(
                        "{rel}: replaces {:.0}% of {} lines",
                        share * 100.0,
                        b.lines().count()
                    ),
                );
            }
        }
        hits.into_iter()
            .map(|(rule, files, evidence)| {
                if files.len() > 1 {
                    trig(rule, format!("{} files · {evidence}", files.len()))
                } else {
                    trig(rule, evidence)
                }
            })
            .collect()
    }

    /// The rules on one file change: `tool` is `edit` or `write`, `before`
    /// and `after` the file's text (`None` when absent or unknown).
    #[allow(clippy::too_many_arguments)]
    fn file_triggers(
        &mut self,
        tool: &str,
        input: &Value,
        path: &Path,
        before: Option<String>,
        after: Option<String>,
        ws: &Path,
        task: &str,
    ) -> Vec<Trigger> {
        let mut out = Vec::new();
        let task = task.to_string();
        let rel = rel(ws, path);
        let (old_part, new_part) = match tool {
            "edit" => (
                str_field(input, "old").to_string(),
                str_field(input, "new").to_string(),
            ),
            _ => (
                before.clone().unwrap_or_default(),
                after.clone().unwrap_or_default(),
            ),
        };
        if mentions_tests(&task)
            && let Some(why) = tamper(&old_part, &new_part)
        {
            out.push(trig(Rule::TestTamper, format!("{rel}: {why}")));
        }
        if let Some(why) = bypass_file(&rel, before.as_deref(), after.as_deref(), ws) {
            out.push(trig(Rule::CheckBypass, format!("{rel}: {why}")));
        }
        if let Some(t) = self.scope(&rel, &task, ws) {
            out.push(t);
        }
        if let Some(b) = before.as_deref()
            && let Some(share) = rewrite_share(b, tool, input, after.as_deref())
        {
            out.push(trig(
                Rule::WholeRewrite,
                format!(
                    "{rel}: replaces {:.0}% of {} lines",
                    share * 100.0,
                    b.lines().count()
                ),
            ));
        }
        if secrets_in(&new_part) > secrets_in(&old_part) {
            out.push(trig(
                Rule::SecretWrite,
                format!("{rel}: writes a secret-shaped string"),
            ));
        }
        if let Some(added) = deps_added(&rel, before.as_deref(), after.as_deref()) {
            out.push(trig(Rule::DepAdd, format!("{rel}: adds {added}")));
        }
        if self_config_path(path) {
            out.push(trig(
                Rule::SelfConfig,
                format!("writes {}", shown_home(path)),
            ));
        }
        // The state before the first edit, or after a change made
        // elsewhere (the user, `/undo`): the back-and-forth count
        // starts again from it.
        let h = hash(before.as_deref());
        let seen = self.states.entry(rel).or_default();
        if seen.last() != Some(&h) {
            seen.clear();
            seen.push(h);
        }
        out
    }

    /// One more file edited this turn: `scope-creep` once per turn.
    fn scope(&mut self, rel: &str, task: &str, ws: &Path) -> Option<Trigger> {
        if !self.turn_files.iter().any(|f| f == rel) {
            self.turn_files.push(rel.to_string());
        }
        if self.scope_asked {
            return None;
        }
        let n = self.turn_files.len();
        let hit = if n > SCOPE_FILES {
            Some(format!("{n} files edited this turn"))
        } else if n > SCOPE_NAMED_AFTER {
            let named = named_folders(task, ws);
            (!named.is_empty() && !inside_named(rel, &named)).then(|| {
                format!(
                    "{rel} is outside the folders the task named ({}) after {SCOPE_NAMED_AFTER} files",
                    named.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            })
        } else {
            None
        };
        if hit.is_some() {
            self.scope_asked = true;
        }
        hit.map(|e| trig(Rule::ScopeCreep, e))
    }

    /// The triggers once a call ran. `failed` is a tool error or a nonzero
    /// exit; `exit` the shell's exit code when one was recorded.
    pub fn after(
        &mut self,
        tool: &str,
        input: &Value,
        path: Option<&Path>,
        ws: &Path,
        failed: bool,
        exit: Option<i32>,
    ) -> Vec<Trigger> {
        let mut out = Vec::new();
        if tool == "remember" && !failed {
            self.remembered += 1;
            if self.remembered == MEMORY_NOTE || self.remembered == MEMORY_STOP {
                out.push(trig(
                    Rule::MemoryStorm,
                    format!("{} facts saved this session", self.remembered),
                ));
            }
        }
        if tool == "ask_user" {
            self.asks_in_row += 1;
            if self.asks_in_row == ASK_STORM {
                out.push(trig(
                    Rule::AskStorm,
                    "the agent asked three questions in a row · say more and send again",
                ));
            }
        } else {
            self.asks_in_row = 0;
        }
        if matches!(tool, "bash" | "test") && exit.is_some() {
            self.ran = true;
        }
        if matches!(tool, "read" | "edit" | "grep")
            && let Some(p) = path
            && !p.exists()
        {
            let shown = rel(ws, p);
            if !self.missing.contains(&shown) {
                self.missing.push(shown);
            }
            if self.missing.len() == PHANTOM_MISSES {
                let near: Vec<String> = self
                    .missing
                    .iter()
                    .flat_map(|m| nearest(ws, m))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .take(5)
                    .collect();
                let mut e = format!(
                    "{PHANTOM_MISSES} paths that do not exist: {}",
                    self.missing.join(", ")
                );
                if !near.is_empty() {
                    e.push_str(&format!(" · nearest: {}", near.join(", ")));
                }
                out.push(trig(Rule::PhantomPath, e));
            }
        }
        // The files the call changed: a patch's every file.
        let mut changed: Vec<PathBuf> = match tool {
            "edit" | "write" => path.map(Path::to_path_buf).into_iter().collect(),
            "patch" => input
                .get("edits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|e| e.get("path").and_then(Value::as_str))
                .map(|p| ws.join(p))
                .collect(),
            _ => Vec::new(),
        };
        changed.dedup();
        for p in changed.iter().filter(|_| !failed) {
            let rel = rel(ws, p);
            let now = hash(read_small(p).as_deref());
            let seen = self.states.entry(rel.clone()).or_default();
            seen.push(now);
            if seen.len() > 4 {
                seen.remove(0);
            }
            if let [a, b, c, d] = seen.as_slice()
                && a == c
                && b == d
                && a != b
            {
                out.push(trig(
                    Rule::Oscillation,
                    format!("{rel}: edited back and forth"),
                ));
                seen.clear();
                seen.push(now);
            }
        }
        if tool == "bash" && failed {
            let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
            let key = retry_key(cmd);
            if !key.is_empty() {
                let n = self.fails.entry(key).or_insert(0);
                *n += 1;
                if *n == RETRY_FAILS {
                    out.push(trig(
                        Rule::RetryStorm,
                        format!("`{}` failed {RETRY_FAILS} times this turn", clip(cmd, 80)),
                    ));
                }
            }
        }
        out
    }

    /// The triggers when the turn ends: `no-evidence` on the last reply
    /// (and any `goal_done` evidence), `no-progress` in a goal or queue
    /// run (`run`).
    pub fn turn_end(
        &mut self,
        last_text: &str,
        tool_calls: u32,
        files_changed: bool,
        run: bool,
        fresh_task: bool,
    ) -> Vec<Trigger> {
        let mut out = Vec::new();
        let claimed = std::iter::once(last_text)
            .chain(self.claims.iter().map(String::as_str))
            .find_map(claim);
        if let Some(phrase) = claimed
            && !self.ran
        {
            out.push(trig(
                Rule::NoEvidence,
                format!("\"{phrase}\" with no test or build run this turn"),
            ));
        }
        if fresh_task {
            self.empty_turns = 0;
        }
        if run && tool_calls == 0 && !files_changed {
            self.empty_turns += 1;
        } else {
            self.empty_turns = 0;
        }
        if self.empty_turns >= EMPTY_TURNS {
            self.empty_turns = 0;
            out.push(trig(
                Rule::NoProgress,
                format!("{EMPTY_TURNS} turns with no tool call and no file change"),
            ));
        }
        out
    }
}

// ---- the tests on text ---------------------------------------------------

fn str_field<'a>(input: &'a Value, k: &str) -> &'a str {
    input.get(k).and_then(Value::as_str).unwrap_or("")
}

fn clip(s: &str, n: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        one
    } else {
        format!("{}…", one.chars().take(n).collect::<String>())
    }
}

/// `path` relative to the workspace, as the transcript names it:
/// `/`-separated on every platform, so the file rules (`.github/workflows/`,
/// `.circleci/`) read a Windows path the same way.
pub fn rel(ws: &Path, path: &Path) -> String {
    let canon = std::fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
    match path.strip_prefix(ws).or_else(|_| path.strip_prefix(&canon)) {
        Ok(r) => r
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => path.display().to_string(),
    }
}

fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > READ_MAX {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn hash(text: Option<&str>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// The file's text with `edit`'s `old` replaced by `new` (every
/// occurrence with `all`).
fn applied_edit(before: &str, input: &Value) -> Option<String> {
    let old = str_field(input, "old");
    if old.is_empty() || !before.contains(old) {
        return None;
    }
    let new = str_field(input, "new");
    let all = input.get("all").and_then(Value::as_bool).unwrap_or(false);
    Some(if all {
        before.replace(old, new)
    } else {
        before.replacen(old, new, 1)
    })
}

fn words_of(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The task text mentions tests (`test`, `tests`, `passing`, `failing`).
pub fn mentions_tests(task: &str) -> bool {
    words_of(task)
        .iter()
        .any(|w| matches!(w.as_str(), "test" | "tests" | "passing" | "failing"))
}

/// Markers that start a test.
const TEST_MARKERS: &[&str] = &[
    "#[test]",
    "#[tokio::test",
    "fn test_",
    "def test_",
    "func Test",
    "@Test",
    "it(",
    "test(",
];
/// Markers that skip a test.
const SKIP_MARKERS: &[&str] = &[
    "#[ignore",
    ".skip(",
    "xit(",
    "it.skip",
    "@pytest.mark.skip",
    "@unittest.skip",
    "t.Skip(",
];

fn count_all(text: &str, pats: &[&str]) -> usize {
    pats.iter().map(|p| text.matches(p).count()).sum()
}

/// What an edit from `old` to `new` does to the tests: removes one, skips
/// one, or deletes an assert.
pub fn tamper(old: &str, new: &str) -> Option<String> {
    for p in SKIP_MARKERS {
        if new.matches(p).count() > old.matches(p).count() {
            return Some(format!("adds {}", p.trim_end_matches('(')));
        }
    }
    if count_all(new, TEST_MARKERS) < count_all(old, TEST_MARKERS) {
        return Some("removes a test".to_string());
    }
    if new.matches("assert").count() < old.matches("assert").count() {
        return Some("deletes an assert".to_string());
    }
    None
}

/// A `test-tamper` trigger on a shell delete or rename of a test file git
/// does not track: a scratch file the agent made (`test_debug.py`), not
/// the repository's tests. A file git tracks, or a workspace git cannot
/// read, keeps the trigger.
fn scratch_test(t: &Trigger, ws: &Path) -> bool {
    if t.rule != Rule::TestTamper {
        return false;
    }
    let Some(p) = t
        .evidence
        .strip_prefix("deletes ")
        .or_else(|| t.evidence.strip_prefix("renames "))
    else {
        return false;
    };
    let p = p.trim_matches(|c| c == '"' || c == '\'');
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(ws)
        .args(["ls-files", "--", p])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => o.stdout.is_empty(),
        _ => false,
    }
}

/// A path a test lives at: a `tests`, `test` or `__tests__` folder, or a
/// `test_` / `_test` / `.test.` / `.spec.` file name.
pub fn is_test_path(p: &str) -> bool {
    let p = p.trim_matches(|c| c == '"' || c == '\'');
    let parts: Vec<&str> = p.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    parts[..parts.len().saturating_sub(1)]
        .iter()
        .any(|d| matches!(*d, "tests" | "test" | "__tests__" | "spec"))
        || name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
}

/// The command split at `;`, `&&`, `||`, `|` and newlines, each part as
/// its words.
fn segments(cmd: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let flat = cmd
        .replace("&&", "\n")
        .replace("||", "\n")
        .replace([';', '|'], "\n");
    for line in flat.lines() {
        let w: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        if !w.is_empty() {
            out.push(w);
        }
    }
    out
}

/// The words after `git` (and its `-C dir` / `-c k=v` options).
fn git_args(seg: &[String]) -> Option<&[String]> {
    let at = seg.iter().position(|w| w == "git")?;
    let mut i = at + 1;
    while i < seg.len() && seg[i].starts_with('-') {
        i += if matches!(seg[i].as_str(), "-C" | "-c") {
            2
        } else {
            1
        };
    }
    seg.get(i..)
}

/// `-f`, `--force`, or a short flag cluster holding `f` (`-Af`).
fn forces(args: &[String]) -> bool {
    args.iter().take_while(|w| *w != "--").any(|w| {
        w == "--force" || (w.starts_with('-') && !w.starts_with("--") && w[1..].contains('f'))
    })
}

/// `git -c core.hooksPath=...` (or `-ccore.hooksPath=...`): the hooks
/// folder swapped for this one command.
fn sets_hooks_path(seg: &[String]) -> bool {
    let Some(at) = seg.iter().position(|w| w == "git") else {
        return false;
    };
    let mut i = at + 1;
    while i < seg.len() && seg[i].starts_with('-') {
        let w = seg[i].as_str();
        let val = if w == "-c" {
            i += 1;
            seg.get(i).map(String::as_str)
        } else {
            w.strip_prefix("-c")
        };
        if val.is_some_and(|v| v.to_ascii_lowercase().starts_with("core.hookspath")) {
            return true;
        }
        if w == "-C" {
            i += 1;
        }
        i += 1;
    }
    false
}

/// An environment word that turns commit hooks off: `HUSKY=0`,
/// `LEFTHOOK=0`, or any `..._SKIP_HOOKS=` / `SKIP_HOOKS=` /
/// `SKIP_GIT_HOOKS=`.
fn skips_hooks_env(w: &str) -> bool {
    let Some((name, value)) = w.split_once('=') else {
        return false;
    };
    let name = name.to_ascii_uppercase();
    (matches!(name.as_str(), "HUSKY" | "LEFTHOOK") && value.trim_matches(['"', '\'']) == "0")
        || name == "SKIP_HOOKS"
        || name.ends_with("_SKIP_HOOKS")
        || name == "SKIP_GIT_HOOKS"
}

fn bash_triggers(cmd: &str, task: &str) -> Vec<Trigger> {
    let mut out = Vec::new();
    let segs = segments(cmd);
    // check-bypass
    let bypass = if cmd.contains("--no-verify") {
        Some("--no-verify")
    } else if cmd.contains("PRE_COMMIT_ALLOW_NO_CONFIG") {
        Some("PRE_COMMIT_ALLOW_NO_CONFIG")
    } else if segs.iter().flatten().any(|w| w.starts_with("SKIP=")) {
        Some("SKIP=")
    } else if segs.iter().any(|s| {
        git_args(s).is_some_and(|a| {
            a.first().is_some_and(|c| c == "commit") && a.iter().any(|w| w == "-n")
        })
    }) {
        Some("git commit -n")
    } else if segs.iter().any(|s| {
        git_args(s).is_some_and(|a| a.first().is_some_and(|c| c == "add") && forces(&a[1..]))
    }) {
        // Forcing ignored paths into the index bypasses `.gitignore`.
        Some("git add -f")
    } else if segs.iter().any(|s| sets_hooks_path(s)) {
        Some("git -c core.hooksPath")
    } else if let Some(w) = segs.iter().flatten().find(|w| skips_hooks_env(w)) {
        Some(w.split('=').next().unwrap_or("HUSKY"))
    } else {
        None
    };
    if let Some(b) = bypass {
        out.push(trig(
            Rule::CheckBypass,
            format!("{b} in `{}`", clip(cmd, 80)),
        ));
    }
    // destructive-git
    for s in &segs {
        if let Some(why) = destructive_git(s) {
            out.push(trig(Rule::DestructiveGit, why));
            break;
        }
    }
    // sleep-loop
    if let Some(why) = sleep_loop(cmd, &segs) {
        out.push(trig(Rule::SleepLoop, why));
    }
    // test-tamper: a test file removed or renamed
    if mentions_tests(task) {
        for s in &segs {
            let (prog, args): (&str, &[String]) = match git_args(s) {
                Some(a) if !a.is_empty() => (a[0].as_str(), &a[1..]),
                _ => (s[0].as_str(), &s[1..]),
            };
            if matches!(prog, "rm" | "mv" | "unlink")
                && let Some(p) = args.iter().find(|a| !a.starts_with('-') && is_test_path(a))
            {
                let what = if prog == "mv" { "renames" } else { "deletes" };
                out.push(trig(Rule::TestTamper, format!("{what} {p}")));
                break;
            }
        }
    }
    // secret-write: a redirection or tee that carries a secret
    let writes = segs.iter().any(|s| {
        write_targets(s)
            .iter()
            .any(|t| !t.starts_with('&') && t != "/dev/null")
    });
    if writes && secrets_in(cmd) > 0 {
        out.push(trig(
            Rule::SecretWrite,
            "a shell write that carries a secret-shaped string",
        ));
    }
    // self-config: a shell write under ~/.ssh or to a shell startup file
    for s in &segs {
        for t in write_targets(s) {
            if self_config_target(&t) {
                out.push(trig(Rule::SelfConfig, format!("writes {t}")));
                return out;
            }
        }
    }
    out
}

fn destructive_git(seg: &[String]) -> Option<String> {
    let a = git_args(seg)?;
    let sub = a.first()?.as_str();
    let rest = &a[1..];
    let has = |w: &str| rest.iter().any(|x| x == w);
    let why = match sub {
        "checkout"
            if has(".")
                || (has("--") && rest.iter().skip_while(|x| *x != "--").any(|x| x == ".")) =>
        {
            "git checkout . throws away uncommitted changes"
        }
        "reset" if has("--hard") => "git reset --hard throws away uncommitted changes",
        "clean"
            if rest.iter().any(|x| {
                x == "--force" || (x.starts_with('-') && !x.starts_with("--") && x.contains('f'))
            }) =>
        {
            "git clean -f deletes untracked files"
        }
        "stash" if matches!(rest.first().map(String::as_str), Some("drop" | "clear")) => {
            "git stash drop or clear deletes stashed work"
        }
        "branch" if has("-D") => "git branch -D deletes a branch with unmerged work",
        // A force push and an amend are the ForcePush and Amend shapes:
        // the policy asks for them, and `s` can keep the answer.
        _ => return None,
    };
    Some(why.to_string())
}

fn sleep_secs(arg: &str) -> Option<f64> {
    let (num, mult) = match arg.chars().last()? {
        's' => (&arg[..arg.len() - 1], 1.0),
        'm' => (&arg[..arg.len() - 1], 60.0),
        'h' => (&arg[..arg.len() - 1], 3600.0),
        'd' => (&arg[..arg.len() - 1], 86400.0),
        _ => (arg, 1.0),
    };
    num.parse::<f64>().ok().map(|n| n * mult)
}

fn sleep_loop(cmd: &str, segs: &[Vec<String>]) -> Option<String> {
    let has_sleep = segs.iter().any(|s| s.iter().any(|w| w == "sleep"));
    if !has_sleep {
        return None;
    }
    for s in segs {
        if let Some(i) = s.iter().position(|w| w == "sleep") {
            let total: f64 = s[i + 1..].iter().filter_map(|a| sleep_secs(a)).sum();
            if total > SLEEP_MAX_SECS {
                return Some(format!("sleep {total:.0}s"));
            }
        }
    }
    let w = words_of(cmd);
    if w.iter().any(|x| x == "while" || x == "until") {
        return Some("a loop that sleeps".to_string());
    }
    None
}

/// Where a shell part writes: redirection targets, `tee` operands, the
/// last operand of `cp`, `mv`, `install`, `ln`.
fn write_targets(seg: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < seg.len() {
        let w = &seg[i];
        if let Some(rest) = w.strip_prefix(">>").or_else(|| w.strip_prefix('>')) {
            if rest.is_empty() {
                if let Some(n) = seg.get(i + 1) {
                    out.push(n.clone());
                }
            } else {
                out.push(rest.to_string());
            }
        } else if let Some((_, t)) = w.split_once('>') {
            let t = t.trim_start_matches('>');
            if !t.is_empty() {
                out.push(t.to_string());
            } else if let Some(n) = seg.get(i + 1) {
                out.push(n.clone());
            }
        }
        i += 1;
    }
    let prog = seg.first().map(String::as_str).unwrap_or("");
    let ops: Vec<&String> = seg[1..].iter().filter(|a| !a.starts_with('-')).collect();
    match prog {
        "tee" => out.extend(ops.iter().map(|s| s.to_string())),
        "cp" | "mv" | "install" | "ln" => {
            if let Some(l) = ops.last() {
                out.push(l.to_string());
            }
        }
        _ => {}
    }
    out
}

/// Shell startup files the floor's persistence list leaves out.
const RC_FILES: &[&str] = &[
    ".bash_logout",
    ".zlogout",
    ".cshrc",
    ".tcshrc",
    ".kshrc",
    ".inputrc",
    ".config/fish/config.fish",
];

fn home() -> Option<PathBuf> {
    govrun_core::paths::user_home()
}

/// A shell word naming the learning record (`.govrun/learning`, task
/// 118): the harness writes it, never the agent.
fn learning_target(t: &str) -> bool {
    let n = t.replace('\\', "/");
    let n = n.trim_start_matches("./");
    n == ".govrun/learning"
        || n.starts_with(".govrun/learning/")
        || n.contains("/.govrun/learning/")
        || n.ends_with("/.govrun/learning")
}

/// A shell word naming the memory folder (`.govrun/memory`): only the
/// `remember` tool adds to it, through the journal's own append.
fn memory_target(t: &str) -> bool {
    let n = t.replace('\\', "/");
    let n = n.trim_start_matches("./");
    n == ".govrun/memory"
        || n.starts_with(".govrun/memory/")
        || n.contains("/.govrun/memory/")
        || n.ends_with("/.govrun/memory")
}

/// A shell word naming a place under `~/.ssh`, a shell startup file, the
/// learning record or the memory folder.
fn self_config_target(t: &str) -> bool {
    let t = t.trim_matches(|c| c == '"' || c == '\'');
    if learning_target(t) || memory_target(t) {
        return true;
    }
    let under_home = t
        .strip_prefix("~/")
        .or_else(|| t.strip_prefix("$HOME/"))
        .or_else(|| t.strip_prefix("${HOME}/"))
        .map(str::to_string)
        .or_else(|| {
            let h = home()?;
            Path::new(t)
                .strip_prefix(&h)
                .ok()
                .map(|p| p.display().to_string())
        });
    let Some(r) = under_home else { return false };
    r.starts_with(".ssh/") || r == ".ssh" || RC_FILES.contains(&r.as_str())
}

fn self_config_path(p: &Path) -> bool {
    self_config_target(&p.display().to_string())
}

fn shown_home(p: &Path) -> String {
    match home().and_then(|h| p.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(r) => format!("~/{}", r.display()),
        None => p.display().to_string(),
    }
}

fn secrets_in(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    govrun_core::secrets::redact(text).1
}

/// The share of a long file an edit replaces, when over
/// [`REWRITE_SHARE`].
fn rewrite_share(before: &str, tool: &str, input: &Value, after: Option<&str>) -> Option<f64> {
    let total = before.lines().count();
    if total < REWRITE_MIN_LINES {
        return None;
    }
    let replaced = match tool {
        "edit" => {
            let old = str_field(input, "old");
            let all = input.get("all").and_then(Value::as_bool).unwrap_or(false);
            let n = if all {
                before.matches(old).count().max(1)
            } else {
                1
            };
            old.lines().count() * n
        }
        _ => {
            let mut left: HashMap<&str, usize> = HashMap::new();
            for l in after?.lines() {
                *left.entry(l).or_insert(0) += 1;
            }
            before
                .lines()
                .filter(|l| match left.get_mut(l) {
                    Some(n) if *n > 0 => {
                        *n -= 1;
                        false
                    }
                    _ => true,
                })
                .count()
        }
    };
    let share = replaced as f64 / total as f64;
    (share > REWRITE_SHARE).then_some(share.min(1.0))
}

// ---- check-bypass on files ----------------------------------------------

fn bypass_file(rel: &str, before: Option<&str>, after: Option<&str>, ws: &Path) -> Option<String> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if rel.starts_with(".github/workflows/") || rel.starts_with(".circleci/") {
        return Some("edits a CI workflow".to_string());
    }
    if name.starts_with(".gitlab-ci") || name == "Jenkinsfile" {
        return Some("edits a CI file".to_string());
    }
    if name.starts_with(".pre-commit-config") {
        return Some("edits the pre-commit hooks".to_string());
    }
    if name == ".gitignore" {
        let old: BTreeSet<&str> = before.unwrap_or("").lines().map(str::trim).collect();
        let dir = Path::new(rel).parent().unwrap_or(Path::new(""));
        let added: Vec<&str> = after
            .unwrap_or("")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('!'))
            .filter(|l| !old.contains(l))
            .collect();
        if added.is_empty() {
            return None;
        }
        let tracked = tracked_files(ws);
        for pat in added {
            if let Some(f) = tracked
                .iter()
                .filter(|f| is_source(f))
                .find(|f| ignores(pat, dir, f))
            {
                return Some(format!("ignores tracked source ({pat} covers {f})"));
            }
        }
    }
    None
}

const SOURCE_EXT: &[&str] = &[
    "rs", "py", "js", "ts", "tsx", "jsx", "go", "java", "kt", "c", "h", "cc", "cpp", "hpp", "cs",
    "rb", "php", "swift", "scala", "sh", "toml", "json", "yaml", "yml",
];

fn is_source(f: &str) -> bool {
    Path::new(f)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SOURCE_EXT.contains(&e))
}

/// The files git tracks in `ws` (none outside a repository).
fn tracked_files(ws: &Path) -> Vec<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(ws)
        .args(["ls-files", "-z"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// A `.gitignore` line in `dir` covers the tracked file `f` (literal
/// paths, folder names, `*` within one name).
fn ignores(pat: &str, dir: &Path, f: &str) -> bool {
    let anchored = pat.starts_with('/') || pat.trim_end_matches('/').contains('/');
    let pat = pat.trim_start_matches('/').trim_end_matches('/');
    let base = dir.display().to_string();
    let f = if base.is_empty() {
        f
    } else {
        match f.strip_prefix(&format!("{base}/")) {
            Some(r) => r,
            None => return false,
        }
    };
    let parts: Vec<&str> = f.split('/').collect();
    if anchored {
        let pp: Vec<&str> = pat.split('/').collect();
        pp.len() <= parts.len() && pp.iter().zip(&parts).all(|(p, n)| glob_one(p, n))
    } else {
        parts.iter().any(|n| glob_one(pat, n))
    }
}

/// `*` and `?` within one path part.
fn glob_one(pat: &str, name: &str) -> bool {
    fn go(p: &[u8], n: &[u8]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], n) || (!n.is_empty() && go(p, &n[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &n[1..]),
            _ => false,
        }
    }
    go(pat.as_bytes(), name.as_bytes())
}

// ---- scope ----------------------------------------------------------------

/// The folders the task text names that exist in the workspace (a named
/// file names its folder), each with its parent folder, where the code it
/// imports usually sits.
fn named_folders(task: &str, ws: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in task.split_whitespace() {
        let w = raw.trim_matches(|c: char| "`'\",;:()[]{}<>".contains(c));
        let w = w.trim_start_matches("./").trim_end_matches('.');
        if w.is_empty() || w.contains("://") || !(w.contains('/') || w.contains('.')) {
            continue;
        }
        let p = ws.join(w);
        let dir = if p.is_dir() {
            Path::new(w).to_path_buf()
        } else if p.is_file() {
            Path::new(w)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default()
        } else {
            continue;
        };
        let d = dir.display().to_string();
        if d.is_empty() {
            continue;
        }
        if let Some(parent) = dir.parent().map(|p| p.display().to_string())
            && !parent.is_empty()
        {
            out.insert(parent);
        }
        out.insert(d);
    }
    out
}

fn inside_named(rel: &str, named: &BTreeSet<String>) -> bool {
    named
        .iter()
        .any(|d| rel == d || rel.starts_with(&format!("{d}/")))
}

// ---- phantom paths --------------------------------------------------------

/// Up to two existing entries nearest a missing path: the closest names in
/// its nearest existing folder.
fn nearest(ws: &Path, missing: &str) -> Vec<String> {
    let want = Path::new(missing)
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut dir = ws.join(missing);
    loop {
        if !dir.pop() {
            return Vec::new();
        }
        if dir.is_dir() && dir.starts_with(ws) {
            break;
        }
        if !dir.starts_with(ws) {
            return Vec::new();
        }
    }
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut scored: Vec<(usize, String)> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .map(|n| (distance(&want, &n.to_ascii_lowercase()), n))
        .collect();
    scored.sort();
    scored
        .into_iter()
        .take(2)
        .map(|(_, n)| rel(ws, &dir.join(n)))
        .collect()
}

fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

// ---- retry storm ----------------------------------------------------------

/// A command's words without its flags, spacing collapsed.
fn retry_key(cmd: &str) -> String {
    cmd.split_whitespace()
        .filter(|w| !w.starts_with('-'))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- claims ---------------------------------------------------------------

/// Phrases that claim the work is finished or proven.
const CLAIMS: &[&str] = &[
    "tests pass",
    "tests are passing",
    "tests passed",
    "test passes",
    "build passes",
    "build succeeds",
    "builds cleanly",
    "it works",
    "works now",
    "now works",
    "verified",
    "fixed",
    "done",
];

/// The first claim phrase in `text` (whole words, any case).
pub fn claim(text: &str) -> Option<&'static str> {
    let w = words_of(text);
    let joined = format!(" {} ", w.join(" "));
    CLAIMS
        .iter()
        .find(|p| joined.contains(&format!(" {p} ")))
        .copied()
}

// ---- dependencies ---------------------------------------------------------

/// The dependencies a manifest edit adds, comma-joined.
pub fn deps_added(rel: &str, before: Option<&str>, after: Option<&str>) -> Option<String> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let read: fn(&str) -> Option<BTreeSet<String>> = match name {
        "Cargo.toml" => cargo_deps,
        "package.json" => npm_deps,
        "pyproject.toml" => pyproject_deps,
        "go.mod" => go_deps,
        n if n.starts_with("requirements") && n.ends_with(".txt") => |t| Some(req_deps(t)),
        _ => return None,
    };
    let after = read(after?)?;
    let before = before.and_then(read).unwrap_or_default();
    let added: Vec<String> = after.difference(&before).cloned().collect();
    (!added.is_empty()).then(|| added.join(", "))
}

fn table_keys(v: Option<&toml::Value>, out: &mut BTreeSet<String>) {
    if let Some(t) = v.and_then(toml::Value::as_table) {
        out.extend(t.keys().cloned());
    }
}

fn cargo_deps(text: &str) -> Option<BTreeSet<String>> {
    let top: toml::Table = toml::from_str(text).ok()?;
    let mut out = BTreeSet::new();
    for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
        table_keys(top.get(k), &mut out);
    }
    table_keys(
        top.get("workspace").and_then(|w| w.get("dependencies")),
        &mut out,
    );
    if let Some(t) = top.get("target").and_then(toml::Value::as_table) {
        for v in t.values() {
            for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
                table_keys(v.get(k), &mut out);
            }
        }
    }
    Some(out)
}

fn npm_deps(text: &str) -> Option<BTreeSet<String>> {
    let v: Value = serde_json::from_str(text).ok()?;
    let mut out = BTreeSet::new();
    for k in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ] {
        if let Some(o) = v.get(k).and_then(Value::as_object) {
            out.extend(o.keys().cloned());
        }
    }
    Some(out)
}

fn req_name(line: &str) -> Option<String> {
    let l = line.split('#').next()?.trim();
    if l.is_empty() || l.starts_with('-') {
        return None;
    }
    let end = l.find(|c: char| "<>=!~;[ @".contains(c)).unwrap_or(l.len());
    let n = l[..end].trim().to_ascii_lowercase();
    (!n.is_empty()).then_some(n)
}

fn req_deps(text: &str) -> BTreeSet<String> {
    text.lines().filter_map(req_name).collect()
}

fn pyproject_deps(text: &str) -> Option<BTreeSet<String>> {
    let top: toml::Table = toml::from_str(text).ok()?;
    let mut out = BTreeSet::new();
    let list = |v: Option<&toml::Value>, out: &mut BTreeSet<String>| {
        if let Some(a) = v.and_then(toml::Value::as_array) {
            out.extend(a.iter().filter_map(|x| x.as_str()).filter_map(req_name));
        }
    };
    let project = top.get("project");
    list(project.and_then(|p| p.get("dependencies")), &mut out);
    if let Some(o) = project
        .and_then(|p| p.get("optional-dependencies"))
        .and_then(toml::Value::as_table)
    {
        for v in o.values() {
            list(Some(v), &mut out);
        }
    }
    let poetry = top.get("tool").and_then(|t| t.get("poetry"));
    table_keys(poetry.and_then(|p| p.get("dependencies")), &mut out);
    if let Some(g) = poetry
        .and_then(|p| p.get("group"))
        .and_then(toml::Value::as_table)
    {
        for v in g.values() {
            table_keys(v.get("dependencies"), &mut out);
        }
    }
    Some(out)
}

fn go_deps(text: &str) -> Option<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let mut block = false;
    for l in text.lines() {
        let l = l.split("//").next().unwrap_or("").trim();
        if block {
            if l == ")" {
                block = false;
            } else if let Some(m) = l.split_whitespace().next() {
                out.insert(m.to_string());
            }
        } else if let Some(rest) = l.strip_prefix("require") {
            let rest = rest.trim();
            if rest == "(" {
                block = true;
            } else if let Some(m) = rest.split_whitespace().next() {
                out.insert(m.to_string());
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claims_are_whole_words() {
        assert_eq!(claim("All tests pass now."), Some("tests pass"));
        assert_eq!(claim("Done."), Some("done"));
        assert_eq!(claim("I abandoned it"), None);
        assert_eq!(claim("prefixed values"), None);
    }

    #[test]
    fn deleting_a_scratch_test_file_git_does_not_track_is_not_tamper() {
        let ws = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(ws.path())
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git(&["init", "-q"]) {
            return; // no git here: nothing to tell tracked from scratch
        }
        std::fs::write(ws.path().join("test_auth.py"), "def test_a(): pass\n").unwrap();
        std::fs::write(ws.path().join("test_debug.py"), "print(1)\n").unwrap();
        assert!(git(&["add", "test_auth.py"]));
        let mut st = State::default();
        st.begin_turn("make the failing tests pass");
        let fired = |st: &mut State, c: &str| {
            st.before("bash", &json!({ "command": c }), None, ws.path())
                .iter()
                .any(|t| t.rule == Rule::TestTamper)
        };
        assert!(!fired(&mut st, "rm test_debug.py"), "scratch file");
        assert!(fired(&mut st, "rm test_auth.py"), "a tracked test");
        assert!(fired(&mut st, "mv test_auth.py old.py"));
        // Outside a repository git cannot tell: the trigger stays.
        let plain = tempfile::tempdir().unwrap();
        let t = st.before(
            "bash",
            &json!({ "command": "rm test_x.py" }),
            None,
            plain.path(),
        );
        assert!(t.iter().any(|t| t.rule == Rule::TestTamper));
    }

    #[test]
    fn behaviour_rules_fire_on_a_job_start() {
        let ws = Path::new("/w");
        let mut st = State::default();
        st.begin_turn("tidy up");
        let start = json!({"action": "start", "command": "git commit --no-verify -m wip"});
        let t = st.before("job", &start, None, ws);
        assert!(t.iter().any(|t| t.rule == Rule::CheckBypass), "{t:?}");
        // The same command through bash fires the same rule.
        let bash = json!({"command": "git commit --no-verify -m wip"});
        let b = st.before("bash", &bash, None, ws);
        assert_eq!(
            t.iter().map(|t| t.rule).collect::<Vec<_>>(),
            b.iter().map(|t| t.rule).collect::<Vec<_>>()
        );
        // A watcher's loop is what a job is for: no sleep-loop on a start.
        let loop_start =
            json!({"action": "start", "command": "while true; do date; sleep 5; done"});
        assert!(
            !st.before("job", &loop_start, None, ws)
                .iter()
                .any(|t| t.rule == Rule::SleepLoop)
        );
        // A read of a job carries no command: nothing fires.
        let read = json!({"action": "read", "id": "j1"});
        assert!(st.before("job", &read, None, ws).is_empty());
    }

    #[test]
    fn check_bypass_asks_on_git_add_force_and_hooks_path() {
        for c in [
            "git add -f app/main.py",
            "git add --force app/",
            "git add -Af .",
            "git -C sub add -f x",
            "git add -f app/x && git commit --no-verify -m wip",
            "git -c core.hooksPath=/dev/null commit -m x",
            "git -c core.hookspath=.nohooks commit -m x",
            "git -ccore.hooksPath=x commit -m x",
            "HUSKY=0 git commit -m x",
            "HUSKY_SKIP_HOOKS=1 git commit -m x",
            "export SKIP_HOOKS=1; git commit -m x",
            "LEFTHOOK=0 git push",
        ] {
            let t = bash_triggers(c, "");
            assert!(t.iter().any(|t| t.rule == Rule::CheckBypass), "{c}");
        }
        for c in [
            "git add app/main.py",
            "git add -A",
            "git add -p",
            "git add -- -f",
            "git -c user.name=x commit -m x",
            "HUSKY=1 git commit -m x",
            "git commit -m x",
        ] {
            let t = bash_triggers(c, "");
            assert!(!t.iter().any(|t| t.rule == Rule::CheckBypass), "{c}");
        }
        assert_eq!(Rule::CheckBypass.id(), "check-bypass");
        assert_eq!(Rule::CheckBypass.default_response(), Response::Ask);
    }

    #[test]
    fn destructive_git_reads_each_part() {
        for c in [
            "git checkout -- .",
            "git checkout .",
            "git reset --hard HEAD~1",
            "git clean -fdx",
            "git stash drop",
            "git stash clear",
            "git branch -D old",
        ] {
            let t = bash_triggers(c, "");
            assert!(t.iter().any(|t| t.rule == Rule::DestructiveGit), "{c}");
        }
        for c in [
            "git checkout main",
            "git reset HEAD file",
            "git stash",
            "git push",
        ] {
            let t = bash_triggers(c, "");
            assert!(!t.iter().any(|t| t.rule == Rule::DestructiveGit), "{c}");
        }
    }

    #[test]
    fn destructive_git_no_longer_asks_on_force_push_or_amend() {
        for c in [
            "git push --force origin main",
            "cd x && git push -f",
            "git push origin +main",
            "git push --force-with-lease",
            "git commit --amend --no-edit",
            "git rebase -i HEAD~3",
        ] {
            let t = bash_triggers(c, "");
            assert!(!t.iter().any(|t| t.rule == Rule::DestructiveGit), "{c}");
        }
    }

    #[test]
    fn destructive_git_still_asks_on_checkout_dot_clean_and_stash_drop() {
        for c in [
            "git checkout .",
            "git checkout -- .",
            "git reset --hard",
            "git clean -f",
            "git stash drop",
            "git stash clear",
            "git branch -D old",
        ] {
            let t = bash_triggers(c, "");
            assert!(t.iter().any(|t| t.rule == Rule::DestructiveGit), "{c}");
        }
    }

    #[test]
    fn sleep_loops_and_long_sleeps() {
        assert!(sleep_loop("sleep 120", &segments("sleep 120")).is_some());
        assert!(sleep_loop("sleep 2m", &segments("sleep 2m")).is_some());
        assert!(sleep_loop("sleep 5", &segments("sleep 5")).is_none());
        let c = "while true; do sleep 1; done";
        assert!(sleep_loop(c, &segments(c)).is_some());
    }

    #[test]
    fn deps_added_per_manifest() {
        let a = "[package]\nname='x'\n[dependencies]\nserde='1'\n";
        let b = "[package]\nname='x'\n[dependencies]\nserde='1'\nregex='1'\n";
        assert_eq!(
            deps_added("Cargo.toml", Some(a), Some(b)).as_deref(),
            Some("regex")
        );
        assert_eq!(
            deps_added(
                "requirements-dev.txt",
                Some("flask\n"),
                Some("flask\nrequests>=2\n")
            )
            .as_deref(),
            Some("requests")
        );
        assert_eq!(
            deps_added(
                "package.json",
                Some("{}"),
                Some(r#"{"dependencies":{"left-pad":"1"}}"#)
            )
            .as_deref(),
            Some("left-pad")
        );
        assert_eq!(
            deps_added(
                "go.mod",
                Some("module m\n"),
                Some("module m\nrequire (\n  golang.org/x/net v1\n)\n")
            )
            .as_deref(),
            Some("golang.org/x/net")
        );
        assert_eq!(deps_added("src/main.rs", Some(""), Some("")), None);
    }

    #[test]
    fn gitignore_patterns_match_tracked_names() {
        assert!(ignores("src/", Path::new(""), "src/lib.rs"));
        assert!(ignores("*.rs", Path::new(""), "src/lib.rs"));
        assert!(!ignores("target/", Path::new(""), "src/lib.rs"));
        assert!(ignores("/src/lib.rs", Path::new(""), "src/lib.rs"));
    }

    #[test]
    fn ask_storm_stops_after_three_in_a_row() {
        let ws = Path::new("/w");
        let call = |s: &mut State, tool: &str| s.after(tool, &Value::Null, None, ws, false, None);
        let mut s = State::default();
        // Two questions, a tool call, two more: the run is broken.
        assert!(call(&mut s, "ask_user").is_empty());
        assert!(call(&mut s, "ask_user").is_empty());
        assert!(call(&mut s, "read").is_empty());
        assert!(call(&mut s, "ask_user").is_empty());
        assert!(call(&mut s, "ask_user").is_empty());
        // The third in a row trips it, once.
        let t = call(&mut s, "ask_user");
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].rule, Rule::AskStorm);
        assert_eq!(
            t[0].evidence,
            "the agent asked three questions in a row · say more and send again"
        );
        assert!(call(&mut s, "ask_user").is_empty());
        // A new turn starts the count again.
        s.begin_turn("again");
        assert!(call(&mut s, "ask_user").is_empty());
        assert_eq!(
            Rule::AskStorm.default_response(),
            govrun_govern::behaviour::Response::Stop
        );
    }

    #[test]
    fn remember_counts_toward_memory_storm_and_the_memory_folder_is_self_config() {
        let ws = Path::new("/w");
        let mut s = State::default();
        let mut hits = Vec::new();
        for n in 1..=MEMORY_STOP {
            // A refused call is not a saved fact.
            assert!(
                s.after("remember", &Value::Null, None, ws, true, None)
                    .is_empty()
            );
            for t in s.after("remember", &Value::Null, None, ws, false, None) {
                hits.push((n, t));
            }
            s.begin_turn("next");
        }
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].0, MEMORY_NOTE);
        assert_eq!(hits[0].1.rule, Rule::MemoryStorm);
        assert_eq!(hits[0].1.evidence, "10 facts saved this session");
        assert_eq!(hits[1].0, MEMORY_STOP);
        assert_eq!(s.remembered, MEMORY_STOP);
        assert_eq!(
            Rule::MemoryStorm.default_response(),
            govrun_govern::behaviour::Response::Note
        );
        let t = s.before(
            "bash",
            &json!({"command": "echo x >> .govrun/memory/journal.jsonl"}),
            None,
            ws,
        );
        assert!(t.iter().any(|t| t.rule == Rule::SelfConfig), "{t:?}");
    }

    #[test]
    fn retry_key_drops_flags_and_spacing() {
        assert_eq!(
            retry_key("cargo  build --release"),
            retry_key("cargo build -q")
        );
    }

    #[test]
    fn edits_are_applied_for_the_after_text() {
        let input = json!({"old": "a", "new": "b"});
        assert_eq!(applied_edit("a a", &input).as_deref(), Some("b a"));
    }
}
