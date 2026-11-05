//! One finished task, condensed from its session log and audit events.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use govrun_agent::SessionLine;
use govrun_core::{Event, EventKind, FinishReason, VerdictKind};
use govrun_learn::{Line, Session, tokens_of_bytes};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::Precedent;
use crate::text::{
    Inside, LARGE, clean_line, clean_outline, hash_bytes, norm_path, read_inside, safe_rel,
    short_cmd, short_target, short_url, terms,
};

/// The task text kept, in chars.
pub const TASK_CHARS: usize = 2_000;
/// A recorded outline kept, in chars.
pub const OUTLINE_CHARS: usize = 1_000;
/// Steps kept per task.
pub const MAX_STEPS: usize = 40;
/// One stored line (a command, a summary, a step), in chars.
const LINE_CHARS: usize = 200;
/// Files at or above this many lines get an outline even when the read
/// did not produce one (the read tool's default threshold).
const OUTLINE_LINES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Failed,
    Stopped,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Completed => "completed",
            Outcome::Failed => "failed",
            Outcome::Stopped => "stopped",
        }
    }
}

/// A file the task read, as it was at the end of the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub path: String,
    /// SHA-256 of the content at index time; empty when unreadable.
    pub hash: String,
    /// Tokens the task's reads of it cost (the largest read).
    pub tokens: u64,
    /// The outline, when one was produced, capped at 1k chars.
    pub outline: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRef {
    pub cmd: String,
    pub ok: bool,
    /// The first line of the result summary, redacted.
    pub summary: String,
}

/// One line of `.govrun/precedents.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub session: String,
    pub task_id: Uuid,
    pub finished: DateTime<Utc>,
    pub outcome: Outcome,
    /// The first user message, redacted, capped at 2k chars.
    pub task: String,
    pub terms: Vec<String>,
    pub files_read: Vec<FileRef>,
    pub files_edited: Vec<String>,
    pub commands: Vec<CommandRef>,
    /// `<rule or tool>: <target>` for every refused call.
    pub blocked: Vec<String>,
    /// `<rule> fired <n> · fix: <guide>` for every sensor rule that fired.
    pub rules_fired: Vec<String>,
    /// The tool sequence, `read src/a.rs`, consecutive repeats folded.
    pub steps: Vec<String>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_micro_usd: u64,
}

fn blocked_or_failed(verdict: &str) -> bool {
    matches!(verdict, "blocked" | "error" | "not run")
}

fn get<'a>(input: &'a Value, k: &str) -> Option<&'a str> {
    input.get(k).and_then(Value::as_str)
}

/// The path of a write or edit: the input's `path`, else the logged
/// `<path> (N bytes)` summary.
fn edited_path(input: &Value, input_summary: Option<&str>) -> Option<String> {
    get(input, "path").map(str::to_string).or_else(|| {
        input_summary.map(|s| match s.rfind(" (") {
            Some(i) => s[..i].to_string(),
            None => s.to_string(),
        })
    })
}

fn fires_word(n: u32) -> String {
    match n {
        1 => "once".to_string(),
        2 => "twice".to_string(),
        n => format!("{n} times"),
    }
}

fn outcome_of(audit: &[Event], lines: &[Line]) -> Outcome {
    for e in audit.iter().rev() {
        if let EventKind::TaskFinished {
            reason, exit_code, ..
        } = &e.kind
        {
            let r = reason.unwrap_or(match exit_code {
                Some(0) => FinishReason::Completed,
                Some(_) => FinishReason::Failed,
                None => FinishReason::Interrupted,
            });
            return match r {
                FinishReason::Completed | FinishReason::Cleared => Outcome::Completed,
                FinishReason::Failed => Outcome::Failed,
                FinishReason::StoppedByYou | FinishReason::Interrupted => Outcome::Stopped,
            };
        }
    }
    let stop = lines.iter().rev().find_map(|l| match l {
        Line::End { stop, .. } => Some(stop.as_str()),
        _ => None,
    });
    match stop {
        Some("end_turn") => Outcome::Completed,
        Some("interrupted" | "budget" | "max_tool_calls") | None => Outcome::Stopped,
        Some(_) => Outcome::Failed,
    }
}

/// `<rule>: <target>` for each denied verdict, the target taken from the
/// call that started just before it.
fn blocked_from_audit(audit: &[Event]) -> Vec<String> {
    let mut out = Vec::new();
    let mut last_started: BTreeMap<String, String> = BTreeMap::new();
    for e in audit {
        match &e.kind {
            EventKind::ToolCallStarted { tool, summary, .. } => {
                last_started.insert(tool.clone(), summary.clone());
            }
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Deny,
                rule,
                ..
            } => {
                let what = rule.clone().unwrap_or_else(|| tool.clone());
                let target = last_started.get(tool).cloned().unwrap_or_default();
                let item = if target.is_empty() {
                    what
                } else {
                    format!("{what}: {target}")
                };
                if let Some(c) = clean_line(&item, LINE_CHARS) {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

impl Precedent {
    /// Builds the entry for one finished session. `session` is the log's
    /// id; `audit` the task's events (its task id, finish reason and
    /// denied verdicts). Files are hashed and outlined only inside
    /// `workspace` (the log's recorded `cwd` is never trusted for that).
    /// `None` when the log has no user message.
    pub fn index_session(
        workspace: &Path,
        session: &str,
        lines: &[SessionLine],
        audit: &[Event],
    ) -> Option<Entry> {
        let parsed: Vec<Line> = lines
            .iter()
            .filter_map(|l| serde_json::to_string(l).ok())
            .filter_map(|t| govrun_learn::parse_line(&t))
            .collect();
        Self::index_lines(workspace, session, parsed, audit)
    }

    /// [`Precedent::index_session`] over a log on disk, read with
    /// govrun-learn's lossy line reader.
    pub fn index_log(
        workspace: &Path,
        path: &Path,
        audit: &[Event],
    ) -> std::io::Result<Option<Entry>> {
        let f = std::fs::File::open(path)?;
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session")
            .to_string();
        let s = Session::read(&id, std::io::BufReader::new(f));
        Ok(Self::index_lines(workspace, &id, s.lines, audit))
    }

    /// The indexer over parsed lines.
    pub fn index_lines(
        workspace: &Path,
        session: &str,
        lines: Vec<Line>,
        audit: &[Event],
    ) -> Option<Entry> {
        let mut seen_start = false;
        let mut started: Option<DateTime<Utc>> = None;
        let mut task = None;
        for l in &lines {
            match l {
                Line::Start { ts, .. } if !seen_start => {
                    seen_start = true;
                    started = ts
                        .as_deref()
                        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                        .map(|d| d.with_timezone(&Utc));
                }
                Line::User { text, .. } if task.is_none() => task = Some(text.clone()),
                _ => {}
            }
        }
        let task_raw = task?;
        let task: String = govrun_learn::clean::display(&task_raw)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(TASK_CHARS)
            .collect();

        let mut reads: Vec<(String, u64, bool)> = Vec::new();
        let mut edited: Vec<String> = Vec::new();
        let mut commands: Vec<CommandRef> = Vec::new();
        let mut session_blocked: Vec<String> = Vec::new();
        let mut steps: Vec<String> = Vec::new();
        let mut fires: BTreeMap<String, (u32, Option<String>)> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();

        for l in &lines {
            match l {
                Line::Tool {
                    tool,
                    input,
                    input_summary,
                    bytes,
                    summary,
                    verdict,
                    ..
                } => {
                    let target = match tool.as_str() {
                        "bash" => get(input, "command").map(str::to_string),
                        "write" | "edit" => edited_path(input, input_summary.as_deref()),
                        "fetch" => get(input, "url").map(str::to_string),
                        _ => get(input, "path")
                            .or_else(|| get(input, "pattern"))
                            .map(str::to_string),
                    }
                    .map(|t| {
                        if tool == "bash" {
                            short_cmd(&t)
                        } else if tool == "fetch" {
                            short_url(&t)
                        } else {
                            norm_path(&t)
                        }
                    })
                    .unwrap_or_default();
                    let Some(target) = clean_line(&target, LINE_CHARS) else {
                        continue;
                    };
                    if verdict == "blocked" {
                        let item = format!("{tool}: {target}");
                        if !session_blocked.contains(&item) {
                            session_blocked.push(item);
                        }
                        continue;
                    }
                    let step = format!("{tool} {}", short_target(&target));
                    if steps.last() != Some(&step) {
                        steps.push(step);
                    }
                    let ok = !blocked_or_failed(verdict);
                    match tool.as_str() {
                        "read" if ok && safe_rel(&target) => {
                            let tok = tokens_of_bytes(*bytes);
                            let outlined = summary.contains("(outline)");
                            match reads.iter_mut().find(|r| r.0 == target) {
                                Some(r) => {
                                    r.1 = r.1.max(tok);
                                    r.2 |= outlined;
                                }
                                None => reads.push((target.clone(), tok, outlined)),
                            }
                        }
                        "write" | "edit" if ok && safe_rel(&target) => {
                            if !edited.contains(&target) {
                                edited.push(target.clone());
                            }
                        }
                        "bash" => {
                            let ran_ok = ok && summary.contains("→ exit 0");
                            let first = summary.lines().next().unwrap_or("");
                            commands.push(CommandRef {
                                cmd: target.clone(),
                                ok: ran_ok,
                                summary: clean_line(first, LINE_CHARS).unwrap_or_default(),
                            });
                        }
                        _ => {}
                    }
                }
                Line::Issue {
                    rule,
                    fires: n,
                    guide,
                    ..
                } => {
                    if !order.contains(rule) {
                        order.push(rule.clone());
                    }
                    let e = fires.entry(rule.clone()).or_insert((0, None));
                    e.0 = e.0.max(*n).max(1);
                    if guide.is_some() {
                        e.1.clone_from(guide);
                    }
                }
                _ => {}
            }
        }

        let files_read = reads
            .into_iter()
            .map(|(path, tokens, outlined)| {
                let (hash, text) = match read_inside(workspace, &path) {
                    Inside::Bytes(b) => (hash_bytes(&b), String::from_utf8(b).ok()),
                    Inside::Large => (LARGE.to_string(), None),
                    Inside::Missing => (String::new(), None),
                };
                let outline = text.and_then(|text| {
                    if !outlined && text.lines().count() < OUTLINE_LINES {
                        return None;
                    }
                    let ext = Path::new(&path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    clean_outline(&govrun_tools::outline::outline(&ext, &text), OUTLINE_CHARS)
                });
                FileRef {
                    path,
                    hash,
                    tokens,
                    outline,
                }
            })
            .collect();

        let rules_fired = order
            .iter()
            .filter_map(|rule| {
                let (n, guide) = fires.get(rule)?;
                let mut text = format!("{rule} fired {}", fires_word(*n));
                if let Some(g) = guide {
                    let g = g.strip_prefix("guide: ").unwrap_or(g);
                    let fix = g.strip_prefix(&format!("{rule} · ")).unwrap_or(g);
                    text.push_str(&format!(" · fix: {fix}"));
                }
                clean_line(&text, LINE_CHARS)
            })
            .collect();

        let mut blocked = blocked_from_audit(audit);
        if blocked.is_empty() {
            blocked = session_blocked;
        }
        steps.truncate(MAX_STEPS);

        let s = Session {
            id: session.to_string(),
            model: String::new(),
            window: 0,
            started,
            lines,
        };
        let (tokens_in, tokens_out, cost) = s.usage();
        let finished = audit
            .iter()
            .rev()
            .find(|e| matches!(e.kind, EventKind::TaskFinished { .. }))
            .or_else(|| audit.last())
            .map(|e| e.at)
            .or(started)
            .unwrap_or_else(Utc::now);
        Some(Entry {
            session: clean_line(session, LINE_CHARS).unwrap_or_else(|| "session".to_string()),
            task_id: audit.first().map_or(Uuid::nil(), |e| e.task_id),
            finished,
            outcome: outcome_of(audit, &s.lines),
            terms: terms(&task),
            task,
            files_read,
            files_edited: edited,
            commands,
            blocked,
            rules_fired,
            steps,
            tokens_in,
            tokens_out,
            cost_micro_usd: cost,
        })
    }
}
