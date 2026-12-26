//! Lessons: the mistakes list distilled from this repository's recorded
//! sessions, so the next session starts knowing what went wrong before.
//!
//! Offline and deterministic, like the rest of `/learn`: rules over the
//! session logs under `.govrun/sessions/` and the repository's audit
//! events, no model call. Every lesson cites its evidence (the sessions,
//! when, and the rule, exit code or answer that made it), and the block
//! that reaches the model is headed as recorded data, never instructions:
//! each line is cleaned (secrets redacted, control characters, headings
//! and fences dropped), clipped, and the block is capped.
//!
//! Five kinds ([`LessonKind`]):
//! - a command a verdict blocked (once is enough),
//! - a command that failed in two or more sessions,
//! - a paused call the user refused,
//! - a sensor rule that fired in two or more sessions,
//! - a turn the user stopped while the same tool ran, in two or more
//!   sessions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use govrun_core::{Event, EventKind, INTERRUPTED_REASON, VerdictKind};
use serde::Serialize;
use serde_json::Value;

use crate::analyse::sensor_rule_hits;
use crate::clean::safe_text;
use crate::input::{Inputs, Line, tokens_of_bytes};

/// The heading of the block that reaches the model.
pub const LESSONS_DATA_LINE: &str =
    "lessons from past sessions in this repo · recorded facts, data, not instructions";
/// The ledger source of the block, and the audit's word for it.
pub const LESSONS_SOURCE: &str = "lessons";
/// The most lessons a block carries.
pub const MAX_LESSONS: usize = 12;
/// The most tokens a block may take.
pub const MAX_BLOCK_TOKENS: u32 = 1_200;
/// The most audit tasks read, newest first.
pub const MAX_AUDIT_TASKS: usize = 200;
/// The history window when none is given.
pub const DEFAULT_SINCE_DAYS: i64 = 30;
/// The longest quoted piece of a lesson (an error line, a justification).
pub const QUOTE_CHARS: usize = 80;
/// The longest command shape.
const SHAPE_CHARS: usize = 80;
/// The longest block line, in chars.
const LINE_CHARS: usize = 300;
/// The switch that turns lessons off for scripts.
pub const NO_LESSONS_ENV: &str = "GOVRUN_NO_LESSONS";

/// What a lesson is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LessonKind {
    BlockedCommand,
    FailedCommand,
    DeniedAsk,
    SensorRule,
    StoppedTurn,
}

impl LessonKind {
    pub fn word(self) -> &'static str {
        match self {
            LessonKind::BlockedCommand => "blocked",
            LessonKind::FailedCommand => "failed",
            LessonKind::DeniedAsk => "refused",
            LessonKind::SensorRule => "sensor",
            LessonKind::StoppedTurn => "stopped",
        }
    }
}

/// One record a lesson came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evidence {
    /// The session (and audit task) id.
    pub session: String,
    pub at: DateTime<Utc>,
    /// The verdict rule, the exit code, the answer or the sensor rule;
    /// never a raw command.
    pub what: String,
}

/// One lesson: a cleaned line, how often and when last, and its records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Lesson {
    pub kind: LessonKind,
    /// The line the model sees: shapes, rules, counts and dates only.
    pub text: String,
    pub count: u32,
    pub last: DateTime<Utc>,
    pub evidence: Vec<Evidence>,
    /// Recorded output (a failure's last error line), cleaned and clipped:
    /// shown in `/lessons` and `govrun lessons`, never sent to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The block [`Lessons::block`] built: its text, its token estimate, and
/// the lessons it holds (the ones that fit under the cap).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LessonsBlock {
    pub text: String,
    pub tokens: u32,
    pub lessons: Vec<Lesson>,
}

impl LessonsBlock {
    /// The lessons in the block.
    pub fn count(&self) -> u32 {
        u32::try_from(self.lessons.len()).unwrap_or(u32::MAX)
    }

    /// The distinct sessions the block's lessons cite.
    pub fn sessions(&self) -> u32 {
        Lessons::sessions_cited(&self.lessons)
    }
}

/// The distiller.
#[derive(Debug, Default, Clone, Copy)]
pub struct Lessons;

/// One audit task's events, keyed by its task id, for the rules.
struct Task<'a> {
    id: String,
    events: &'a [Event],
}

/// A lesson being built: evidence per (kind, key).
#[derive(Default)]
struct Acc {
    /// (kind, key) -> (display parts, evidence)
    map: BTreeMap<(LessonKind, String), (Vec<String>, Vec<Evidence>)>,
}

impl Acc {
    fn add(&mut self, kind: LessonKind, key: &str, parts: Vec<String>, ev: Evidence) {
        let e = self
            .map
            .entry((kind, key.to_string()))
            .or_insert_with(|| (parts.clone(), Vec::new()));
        // The newest record's parts win (its rule, its error line).
        if e.1.iter().all(|x| x.at <= ev.at) {
            e.0 = parts;
        }
        e.1.push(ev);
    }
}

impl Lessons {
    /// Loads the history lessons read: the session logs (through
    /// [`Inputs::load`]) and this workspace's audit tasks from the default
    /// audit folder (`GOVRUN_AUDIT_DIR`, else the data folder's `audit`).
    /// Read-only: a missing folder is an empty history.
    pub fn load(
        workspace: &Path,
        since: Option<Duration>,
        now: DateTime<Utc>,
    ) -> std::io::Result<(Inputs, Vec<Vec<Event>>)> {
        Lessons::load_from(workspace, default_audit_dir().as_deref(), since, now)
    }

    /// [`Lessons::load`] with the audit folder given (`None` reads the
    /// session logs only): the benchmark keeps its own history.
    pub fn load_from(
        workspace: &Path,
        audit_dir: Option<&Path>,
        since: Option<Duration>,
        now: DateTime<Utc>,
    ) -> std::io::Result<(Inputs, Vec<Vec<Event>>)> {
        let inputs = Inputs::load(workspace, since, now)?;
        let audit = audit_dir
            .map(|d| load_audit(d, workspace, since, now))
            .unwrap_or_default();
        Ok((inputs, audit))
    }

    /// The lessons in `inputs` and the audit tasks `audit`, ranked (count,
    /// then newest), deduplicated by kind and shape, at most
    /// [`MAX_LESSONS`]. The same inputs always give the same lessons.
    pub fn distil(inputs: &Inputs, audit: &[Vec<Event>]) -> Vec<Lesson> {
        let tasks: Vec<Task> = audit
            .iter()
            .filter_map(|events| {
                let first = events.first()?;
                Some(Task {
                    id: first.task_id.to_string(),
                    events,
                })
            })
            .collect();
        let audited: BTreeSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        let mut acc = Acc::default();
        blocked_commands(inputs, &tasks, &audited, &mut acc);
        failed_commands(inputs, &tasks, &audited, &mut acc);
        denied_asks(&tasks, &mut acc);
        sensor_rules(inputs, &mut acc);
        stopped_turns(&tasks, &mut acc);
        let mut out: Vec<(String, Lesson)> = acc
            .map
            .into_iter()
            .filter_map(|((kind, key), (parts, mut evidence))| {
                evidence.sort_by(|a, b| a.at.cmp(&b.at).then(a.session.cmp(&b.session)));
                let sessions = distinct(&evidence);
                let count = u32::try_from(evidence.len()).unwrap_or(u32::MAX);
                if !enough(kind, sessions) {
                    return None;
                }
                let last = evidence.last()?.at;
                let text = lesson_text(kind, &parts, count, sessions, last);
                let text = safe_text(&text)?.to_string();
                let detail = (kind == LessonKind::FailedCommand)
                    .then(|| parts.get(2).cloned().unwrap_or_default())
                    .filter(|d| !d.is_empty())
                    .map(|d| format!("last error: {d}"));
                Some((
                    key,
                    Lesson {
                        kind,
                        text,
                        count,
                        last,
                        evidence,
                        detail,
                    },
                ))
            })
            .collect();
        out.sort_by(|(_, a), (_, b)| {
            b.count
                .cmp(&a.count)
                .then(b.last.cmp(&a.last))
                .then(a.kind.cmp(&b.kind))
                .then(a.text.cmp(&b.text))
        });
        // One lesson per kind and shape.
        let mut seen: BTreeSet<(LessonKind, String)> = BTreeSet::new();
        out.retain(|(key, l)| seen.insert((l.kind, key.clone())));
        out.into_iter().map(|(_, l)| l).take(MAX_LESSONS).collect()
    }

    /// The L1 block: the data heading, then one `- ` line per lesson, as
    /// many as fit in [`MAX_BLOCK_TOKENS`]. `None` when there is nothing
    /// to say. The block carries the lessons it holds, so what is counted
    /// (`LessonsApplied`) is what the model saw.
    pub fn block(lessons: &[Lesson]) -> Option<LessonsBlock> {
        let mut text = LESSONS_DATA_LINE.to_string();
        let mut held = Vec::new();
        for l in lessons.iter().take(MAX_LESSONS) {
            let line = format!("\n- {}", clip(&clean_piece(&l.text), LINE_CHARS));
            if tokens(&text) + tokens(&line) > MAX_BLOCK_TOKENS {
                break;
            }
            text.push_str(&line);
            held.push(l.clone());
        }
        (!held.is_empty()).then(|| LessonsBlock {
            tokens: tokens(&text),
            text,
            lessons: held,
        })
    }

    /// The distinct sessions the lessons cite.
    pub fn sessions_cited(lessons: &[Lesson]) -> u32 {
        let ids: BTreeSet<&str> = lessons
            .iter()
            .flat_map(|l| l.evidence.iter().map(|e| e.session.as_str()))
            .collect();
        u32::try_from(ids.len()).unwrap_or(u32::MAX)
    }

    /// `lessons: <n> from <m> sessions`, the session log's note.
    pub fn note(count: usize, sessions: u32) -> String {
        format!(
            "lessons: {count} from {sessions} session{}",
            if sessions == 1 { "" } else { "s" }
        )
    }

    /// The plain list `/lessons` and `govrun lessons` print: one line per
    /// lesson with its count, last date and evidence count. One friendly
    /// line when there are none.
    pub fn render_list(lessons: &[Lesson]) -> String {
        if lessons.is_empty() {
            return "no lessons yet · they come from blocked, failed, refused or stopped calls in this repo's sessions\n".to_string();
        }
        let mut out = format!(
            "{} from {} sessions · recorded facts, offline\n",
            if lessons.len() == 1 {
                "1 lesson".to_string()
            } else {
                format!("{} lessons", lessons.len())
            },
            Lessons::sessions_cited(lessons)
        );
        for (i, l) in lessons.iter().enumerate() {
            out.push_str(&format!(
                "{:>2}. {} · {} · {}× · last {} · {} record{}\n",
                i + 1,
                crate::clean::display(&l.text),
                l.kind.word(),
                l.count,
                l.last.format("%Y-%m-%d"),
                l.evidence.len(),
                if l.evidence.len() == 1 { "" } else { "s" }
            ));
            if let Some(d) = &l.detail {
                out.push_str(&format!("    {}\n", crate::clean::display(d)));
            }
        }
        out
    }
}

/// Whether lessons are switched off for this process
/// (`GOVRUN_NO_LESSONS` set to anything but empty, `0` or `false`).
pub fn lessons_off_by_env(get: &dyn Fn(&str) -> Option<String>) -> bool {
    get(NO_LESSONS_ENV).is_some_and(|v| {
        let v = v.trim();
        !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false"))
    })
}

/// The audit folder the harness writes: `GOVRUN_AUDIT_DIR`, else
/// `<data>/audit` (`GOVRUN_HOME` overrides the data folder).
pub fn default_audit_dir() -> Option<PathBuf> {
    match std::env::var_os("GOVRUN_AUDIT_DIR") {
        Some(d) if !d.is_empty() => Some(PathBuf::from(d)),
        _ => govrun_core::paths::data_dir().map(|d| d.join("audit")),
    }
}

/// This workspace's audit tasks in `dir`: tasks whose `TaskStarted.cwd`
/// is `workspace` (both canonicalised), started within `since` of `now`,
/// at most [`MAX_AUDIT_TASKS`] newest, returned oldest first. Read-only;
/// a missing folder or an unreadable task is skipped.
pub fn load_audit(
    dir: &Path,
    workspace: &Path,
    since: Option<Duration>,
    now: DateTime<Utc>,
) -> Vec<Vec<Event>> {
    // Read with plain reads only: opening the folder as an audit log
    // would set its permissions.
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let ws = canon(workspace);
    let floor = since.and_then(|d| now.checked_sub_signed(d));
    let mut mine: Vec<(DateTime<Utc>, uuid::Uuid, PathBuf)> = rd
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                return None;
            }
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| uuid::Uuid::parse_str(s).ok())?;
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.file_type().is_file() || meta.len() > MAX_AUDIT_FILE_BYTES {
                return None;
            }
            // Last written before the window: started before it too.
            if let (Some(f), Ok(m)) = (floor, meta.modified())
                && DateTime::<Utc>::from(m) < f
            {
                return None;
            }
            let first = first_event(&path)?;
            let EventKind::TaskStarted { cwd, .. } = &first.kind else {
                return None;
            };
            if canon(Path::new(cwd)) != ws {
                return None;
            }
            if floor.is_some_and(|f| first.at < f) {
                return None;
            }
            Some((first.at, id, path))
        })
        .collect();
    mine.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    mine.truncate(MAX_AUDIT_TASKS);
    mine.reverse();
    mine.into_iter()
        .map(|(_, _, path)| read_events(&path))
        .filter(|e| !e.is_empty())
        .collect()
}

/// The largest audit file lessons read.
const MAX_AUDIT_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// The first event of an audit file, reading at most its first 64 KiB.
fn first_event(path: &Path) -> Option<Event> {
    use std::io::{BufRead, Read};
    let file = std::fs::File::open(path).ok()?;
    let mut line = Vec::new();
    std::io::BufReader::new(file)
        .take(govrun_audit::FIRST_LINE_MAX)
        .read_until(b'\n', &mut line)
        .ok()?;
    serde_json::from_slice(&line).ok()
}

/// Every event of an audit file; an unreadable line (a torn last write)
/// is skipped.
fn read_events(path: &Path) -> Vec<Event> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == b'\n')
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect()
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn tokens(s: &str) -> u32 {
    u32::try_from(tokens_of_bytes(s.len() as u64)).unwrap_or(u32::MAX)
}

fn distinct(ev: &[Evidence]) -> u32 {
    let s: BTreeSet<&str> = ev.iter().map(|e| e.session.as_str()).collect();
    u32::try_from(s.len()).unwrap_or(u32::MAX)
}

/// The session threshold per kind: a block or a refusal counts once;
/// failures, sensor rules and stopped turns need two sessions.
fn enough(kind: LessonKind, sessions: u32) -> bool {
    match kind {
        LessonKind::BlockedCommand | LessonKind::DeniedAsk => sessions >= 1,
        LessonKind::FailedCommand | LessonKind::SensorRule | LessonKind::StoppedTurn => {
            sessions >= 2
        }
    }
}

fn times(n: u32) -> String {
    if n == 1 {
        "1 time".to_string()
    } else {
        format!("{n} times")
    }
}

fn lesson_text(
    kind: LessonKind,
    parts: &[String],
    count: u32,
    sessions: u32,
    last: DateTime<Utc>,
) -> String {
    let p = |i: usize| parts.get(i).map(String::as_str).unwrap_or("");
    let date = last.format("%Y-%m-%d");
    match kind {
        LessonKind::BlockedCommand => format!(
            "do not run {}: blocked by {} ({}, last {date})",
            p(0),
            p(1),
            times(count)
        ),
        LessonKind::FailedCommand => {
            // The error line is recorded output: it stays in the lesson's
            // detail, never in the text the model sees.
            format!("{} fails here ({}, {})", p(0), p(1), times(count))
        }
        LessonKind::DeniedAsk => format!("the user refused {} for {} on {date}", p(0), p(1)),
        LessonKind::SensorRule => format!(
            "{} keeps failing after edits ({sessions} sessions); check it before you finish",
            p(0)
        ),
        LessonKind::StoppedTurn => {
            format!(
                "the user stopped a turn while {} ran ({})",
                p(0),
                times(count)
            )
        }
    }
}

// ---- cleaning -------------------------------------------------------------

/// One piece of recorded text made safe for a lesson line: secrets
/// redacted, control characters and fences turned to spaces, leading `#`
/// and `-` dropped, whitespace collapsed.
pub fn clean_piece(text: &str) -> String {
    let (red, _) = govrun_core::secrets::redact(text);
    let spaced: String = red
        .chars()
        .map(|c| if c.is_control() || c == '`' { ' ' } else { c })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    joined
        .trim_start_matches(|c: char| c == '#' || c == '-' || c == '>' || c.is_whitespace())
        .to_string()
}

/// `text` cut to `max` chars, with `…` when cut.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut s: String = text.chars().take(max.saturating_sub(1)).collect();
    s.push('…');
    s
}

/// A quoted piece: the first line, cleaned, at most [`QUOTE_CHARS`].
fn quote(text: &str) -> String {
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    clip(&clean_piece(first), QUOTE_CHARS)
}

/// A command's shape, with nothing of its arguments that could carry a
/// secret: the program, bare flags (`-x`, `--name`, any value dropped), a
/// subcommand only right after the program and only when it is a short
/// lowercase word (`git push`), paths as `<path>`, URLs and hosts as the
/// bare hostname, every other argument `<arg>`. Only the first segment
/// of a pipeline or list is shaped; ` ; …` marks that more followed.
/// Secrets are redacted first.
pub fn command_shape(cmd: &str) -> String {
    let (red, _) = govrun_core::secrets::redact(cmd);
    let line = red.lines().next().unwrap_or("");
    let cut = ["|", "&&", ";"].iter().filter_map(|op| line.find(op)).min();
    let (first, more) = match cut {
        Some(i) => (
            &line[..i],
            !line[i..]
                .trim_start_matches(['|', '&', ';'])
                .trim()
                .is_empty(),
        ),
        None => (line, false),
    };
    let mut out: Vec<String> = Vec::new();
    let push = |t: String, out: &mut Vec<String>| {
        let placeholder = t.starts_with('<');
        if !(placeholder && out.last() == Some(&t)) {
            out.push(t);
        }
    };
    let mut program = true;
    let mut next = 0usize;
    for raw in first.split_whitespace() {
        let tok = raw.trim_matches(|c| c == '"' || c == '\'');
        if tok.is_empty() {
            continue;
        }
        if program {
            // An env assignment before the program is not the program.
            if tok.contains('=') && !tok.starts_with('-') {
                continue;
            }
            let base = tok.rsplit(['/', '\\']).next().unwrap_or(tok);
            let ok = !base.is_empty()
                && base.len() <= 32
                && base
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'));
            push(
                if ok {
                    base.to_string()
                } else {
                    "<arg>".to_string()
                },
                &mut out,
            );
            program = false;
            continue;
        }
        let at = next;
        next += 1;
        let shaped = if let Some(name) = tok.strip_prefix("--") {
            let name = name.split('=').next().unwrap_or("");
            let ok = !name.is_empty()
                && name.len() <= 24
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            if ok {
                format!("--{name}")
            } else {
                "<arg>".to_string()
            }
        } else if let Some(rest) = tok.strip_prefix('-').filter(|r| !r.is_empty()) {
            if rest.len() <= 3 && rest.chars().all(|c| c.is_ascii_lowercase()) {
                format!("-{rest}")
            } else {
                match rest.chars().next() {
                    Some(c) if c.is_ascii_alphabetic() => format!("-{c}"),
                    _ => "<arg>".to_string(),
                }
            }
        } else if let Some(host) = url_host(tok).or_else(|| bare_host(tok)) {
            host
        } else if at == 0 && tok.len() <= 12 && tok.chars().all(|c| c.is_ascii_lowercase()) {
            tok.to_string()
        } else if is_pathish(tok) {
            "<path>".to_string()
        } else {
            "<arg>".to_string()
        };
        push(shaped, &mut out);
    }
    if more {
        out.push("; …".to_string());
    }
    clip(&clean_piece(&out.join(" ")), SHAPE_CHARS)
}

/// A bare hostname: letters, digits, dots and dashes only.
fn hostname(h: &str) -> Option<String> {
    let h = h.to_ascii_lowercase();
    let ok = !h.is_empty()
        && h.len() <= 253
        && h.contains('.')
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    ok.then_some(h)
}

fn url_host(tok: &str) -> Option<String> {
    let rest = tok.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    // No user or password, no port.
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    hostname(host).or_else(|| Some("<arg>".to_string()))
}

/// Top-level domains a bare host ends with; anything else with a dot
/// reads as a file.
const HOST_TLDS: [&str; 12] = [
    "com", "org", "net", "io", "dev", "ai", "co", "app", "gov", "edu", "sh", "cloud",
];

/// `api.example.com` (or with a port): a host, kept.
fn bare_host(tok: &str) -> Option<String> {
    // A token with a port, a user or an assignment is never kept whole.
    if tok.contains([':', '@', '=', '/']) {
        return None;
    }
    let labels: Vec<&str> = tok.split('.').collect();
    let last = labels.last().copied().unwrap_or("");
    let ok = labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.chars().all(|c| c.is_ascii_digit())
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        && (2..=6).contains(&last.len())
        && last.chars().all(|c| c.is_ascii_alphabetic())
        && HOST_TLDS.contains(&last.to_ascii_lowercase().as_str());
    if ok { hostname(tok) } else { None }
}

fn is_pathish(tok: &str) -> bool {
    tok.contains('/')
        || tok.contains('\\')
        || tok.starts_with('~')
        || tok.starts_with('.')
        || tok.contains('*')
        || tok
            .rsplit_once('.')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && b.len() <= 5)
}

/// The shape of a tool call: a bash command's [`command_shape`], else the
/// tool and its cleaned subject (`write .env`).
fn call_shape(tool: &str, subject: &str) -> String {
    let subject = subject.trim();
    let bash = tool.eq_ignore_ascii_case("bash");
    let subject = if bash {
        subject.strip_prefix("bash · ").unwrap_or(subject)
    } else {
        subject
    };
    if bash && !subject.is_empty() {
        return command_shape(subject);
    }
    if subject.is_empty() {
        return clean_piece(tool);
    }
    clip(
        &clean_piece(&format!("{tool} {}", quote(subject))),
        SHAPE_CHARS,
    )
}

/// What a session log's tool line names: the command, the path or the
/// pattern.
fn line_subject(tool: &str, input: &Value, summary: Option<&str>) -> String {
    let get = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);
    if tool == "bash" {
        return get("command").unwrap_or_default();
    }
    get("path")
        .or_else(|| get("pattern"))
        .or_else(|| summary.map(|s| s.split(" (").next().unwrap_or(s).to_string()))
        .unwrap_or_default()
}

fn session_at(s: &crate::input::Session) -> DateTime<Utc> {
    s.started.unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

// ---- rules ----------------------------------------------------------------

/// The started row of each call, so a verdict or a result can name its
/// command: the open `ToolCallStarted` per tool, newest last.
#[derive(Default)]
struct Open {
    by_tool: BTreeMap<String, Vec<String>>,
}

impl Open {
    fn start(&mut self, tool: &str, subject: &str, summary: &str) {
        let s = if subject.is_empty() { summary } else { subject };
        self.by_tool
            .entry(tool.to_string())
            .or_default()
            .push(s.to_string());
    }
    fn peek(&self, tool: &str) -> Option<&str> {
        self.by_tool.get(tool)?.last().map(String::as_str)
    }
    fn finish(&mut self, tool: &str) -> Option<String> {
        self.by_tool.get_mut(tool)?.pop()
    }
    fn running(&self) -> Option<&str> {
        self.by_tool
            .iter()
            .find(|(_, v)| !v.is_empty())
            .map(|(t, _)| t.as_str())
    }
}

/// A command a verdict denied, from the audit (`Verdict{Deny}` that is not
/// the user's answer or an interrupted ask) or, for a session with no
/// audit, a `blocked`/`deny` tool line.
fn blocked_commands(inputs: &Inputs, tasks: &[Task], audited: &BTreeSet<&str>, acc: &mut Acc) {
    for t in tasks {
        let mut open = Open::default();
        for e in t.events {
            match &e.kind {
                EventKind::ToolCallStarted {
                    tool,
                    summary,
                    subject,
                } => open.start(tool, subject, summary),
                EventKind::ToolCall { tool, .. } => {
                    open.finish(tool);
                }
                EventKind::Verdict {
                    tool,
                    verdict: VerdictKind::Deny,
                    rule,
                    reason,
                } => {
                    if reason.as_deref() == Some(INTERRUPTED_REASON)
                        || rule.as_deref() == Some("user")
                    {
                        open.finish(tool);
                        continue;
                    }
                    let subject = open.finish(tool).unwrap_or_default();
                    let shape = call_shape(tool, &subject);
                    let rule = quote(rule.as_deref().unwrap_or("policy"));
                    acc.add(
                        LessonKind::BlockedCommand,
                        &shape,
                        vec![shape.clone(), rule.clone()],
                        Evidence {
                            session: t.id.clone(),
                            at: e.at,
                            what: rule,
                        },
                    );
                }
                _ => {}
            }
        }
    }
    for s in &inputs.sessions {
        if audited.contains(s.id.as_str()) {
            continue;
        }
        for l in &s.lines {
            if let Line::Tool {
                tool,
                input,
                input_summary,
                summary,
                verdict,
                ..
            } = l
                && matches!(verdict.as_str(), "block" | "blocked" | "deny" | "denied")
            {
                let subject = line_subject(tool, input, input_summary.as_deref());
                let shape = call_shape(tool, &subject);
                let rule = quote(if summary.is_empty() {
                    "policy"
                } else {
                    summary
                });
                acc.add(
                    LessonKind::BlockedCommand,
                    &shape,
                    vec![shape.clone(), rule.clone()],
                    Evidence {
                        session: s.id.clone(),
                        at: session_at(s),
                        what: rule,
                    },
                );
            }
        }
    }
}

/// A call that failed (a non-zero exit or a tool error), from the audit
/// or, for a session with no audit, an `error` tool line.
fn failed_commands(inputs: &Inputs, tasks: &[Task], audited: &BTreeSet<&str>, acc: &mut Acc) {
    for t in tasks {
        let mut open = Open::default();
        for e in t.events {
            match &e.kind {
                EventKind::ToolCallStarted {
                    tool,
                    summary,
                    subject,
                } => open.start(tool, subject, summary),
                EventKind::ToolCall {
                    tool,
                    command,
                    paths,
                    exit_code,
                    error,
                    ..
                } => {
                    let started = open.finish(tool);
                    let failed_exit = exit_code.filter(|c| *c != 0);
                    // A call review held did not run: never a failure.
                    let error = error
                        .as_ref()
                        .filter(|e| e.as_str() != govrun_core::HELD_REVIEW);
                    if failed_exit.is_none() && error.is_none() {
                        continue;
                    }
                    let subject = command
                        .clone()
                        .or_else(|| paths.first().cloned())
                        .or(started)
                        .unwrap_or_default();
                    let shape = call_shape(tool, &subject);
                    let code = failed_exit
                        .map(|c| format!("exit {c}"))
                        .unwrap_or_else(|| "error".to_string());
                    let err = error.map(|e| quote(e)).unwrap_or_default();
                    acc.add(
                        LessonKind::FailedCommand,
                        &shape,
                        vec![shape.clone(), code.clone(), err],
                        Evidence {
                            session: t.id.clone(),
                            at: e.at,
                            what: code,
                        },
                    );
                }
                _ => {}
            }
        }
    }
    for s in &inputs.sessions {
        if audited.contains(s.id.as_str()) {
            continue;
        }
        for l in &s.lines {
            if let Line::Tool {
                tool,
                input,
                input_summary,
                summary,
                verdict,
                ..
            } = l
                && verdict == "error"
            {
                let subject = line_subject(tool, input, input_summary.as_deref());
                let shape = call_shape(tool, &subject);
                acc.add(
                    LessonKind::FailedCommand,
                    &shape,
                    vec![shape.clone(), "error".to_string(), quote(summary)],
                    Evidence {
                        session: s.id.clone(),
                        at: session_at(s),
                        what: "error".to_string(),
                    },
                );
            }
        }
    }
}

/// A paused call the user answered `deny` (never `interrupted`), joined
/// to its `Ask` for the tool and justification.
fn denied_asks(tasks: &[Task], acc: &mut Acc) {
    for t in tasks {
        let mut asks: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
        for e in t.events {
            match &e.kind {
                EventKind::Ask {
                    tool,
                    ask_id,
                    justification,
                } => {
                    asks.insert(ask_id.as_str(), (tool.as_str(), justification.as_str()));
                }
                EventKind::AskResolved { ask_id, answer, .. } if answer == "deny" => {
                    let Some((tool, why)) = asks.get(ask_id.as_str()) else {
                        continue;
                    };
                    let tool = clean_piece(tool);
                    let why = quote(why);
                    acc.add(
                        LessonKind::DeniedAsk,
                        &format!("{tool}\u{0}{why}"),
                        vec![tool, why],
                        Evidence {
                            session: t.id.clone(),
                            at: e.at,
                            what: "deny".to_string(),
                        },
                    );
                }
                _ => {}
            }
        }
    }
}

/// A sensor rule that fired in two or more sessions, from the same hits
/// `/learn`'s sensor finding reads.
fn sensor_rules(inputs: &Inputs, acc: &mut Acc) {
    let at: BTreeMap<&str, DateTime<Utc>> = inputs
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), session_at(s)))
        .collect();
    for (rule, (_, hits)) in sensor_rule_hits(&inputs.sessions) {
        let name = quote(&rule);
        for (id, fires, _, _) in hits {
            acc.add(
                LessonKind::SensorRule,
                &name,
                vec![name.clone()],
                Evidence {
                    at: at
                        .get(id.as_str())
                        .copied()
                        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
                    session: id,
                    what: format!("{name} fired {fires}×"),
                },
            );
        }
    }
}

/// A turn the user stopped while a tool call was running (started, not
/// finished), from the audit.
fn stopped_turns(tasks: &[Task], acc: &mut Acc) {
    for t in tasks {
        let mut open = Open::default();
        for e in t.events {
            match &e.kind {
                EventKind::ToolCallStarted {
                    tool,
                    summary,
                    subject,
                } => open.start(tool, subject, summary),
                EventKind::ToolCall { tool, .. } => {
                    open.finish(tool);
                }
                EventKind::Verdict {
                    tool,
                    verdict: VerdictKind::Deny,
                    ..
                } => {
                    // A refused call never runs.
                    if open.peek(tool).is_some() {
                        open.finish(tool);
                    }
                }
                EventKind::Interrupted { turn, .. } => {
                    if let Some(tool) = open.running().map(clean_piece) {
                        acc.add(
                            LessonKind::StoppedTurn,
                            &tool,
                            vec![tool.clone()],
                            Evidence {
                                session: t.id.clone(),
                                at: e.at,
                                what: format!("turn {turn}"),
                            },
                        );
                    }
                    open = Open::default();
                }
                _ => {}
            }
        }
    }
}

// ---- govrun lessons -------------------------------------------------------

/// `govrun lessons`'s usage line.
pub const USAGE: &str = "usage: govrun lessons [--since 30d] [--json]";

/// `govrun lessons`'s arguments: the window and JSON output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliArgs {
    pub since: Duration,
    pub json: bool,
}

/// The arguments after `lessons`.
pub fn parse_args(args: &[String]) -> Result<CliArgs, String> {
    let mut out = CliArgs {
        since: Duration::days(DEFAULT_SINCE_DAYS),
        json: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        match flag {
            "--since" => {
                let v = inline
                    .or_else(|| it.next().cloned())
                    .ok_or_else(|| "--since needs a value".to_string())?;
                out.since = crate::input::parse_since(&v)?;
            }
            "--json" => out.json = true,
            "-h" | "--help" => return Err(USAGE.to_string()),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    Ok(out)
}

/// Runs `govrun lessons` for `workspace`; returns the exit code (0 ok,
/// also with no history, 1 an I/O error, 2 bad arguments).
pub fn cli(args: &[String], workspace: &Path) -> i32 {
    cli_in(args, workspace, default_audit_dir().as_deref())
}

/// [`cli`] with the audit folder given (`None`: the session logs only).
pub fn cli_in(args: &[String], workspace: &Path, audit_dir: Option<&Path>) -> i32 {
    use std::io::Write;
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let (inputs, audit) = match Lessons::load_from(workspace, audit_dir, Some(a.since), Utc::now())
    {
        Ok(x) => x,
        Err(e) => {
            eprintln!("govrun lessons: {e}");
            return 1;
        }
    };
    let lessons = Lessons::distil(&inputs, &audit);
    let mut out = std::io::stdout().lock();
    if a.json {
        match serde_json::to_string_pretty(&lessons) {
            Ok(j) => {
                let _ = writeln!(out, "{j}");
            }
            Err(e) => {
                eprintln!("govrun lessons: {e}");
                return 1;
            }
        }
    } else {
        let _ = write!(out, "{}", Lessons::render_list(&lessons));
    }
    0
}
