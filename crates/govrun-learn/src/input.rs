//! What `/learn` reads: the session logs, the journal, the brief and the
//! policy. Everything here is read-only.
//!
//! Session lines are parsed by their `t` tag (the shape `govrun-agent`'s
//! `SessionLine` writes) into [`Line`]; a line of a kind this crate does
//! not know, or one that does not parse, is skipped, never an error.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

/// Session logs, relative to the workspace.
pub const SESSIONS_DIR: &str = ".govrun/sessions";
pub const BRIEF_PATH: &str = ".govrun/brief.md";
pub const POLICY_PATH: &str = ".govrun/policy.toml";
pub const DIGEST_PATH: &str = ".govrun/memory/digest.md";
pub const JOURNAL_PATH: &str = ".govrun/memory/journal.jsonl";

/// Compaction starts here when `policy.toml` does not say.
pub const DEFAULT_SOFT_CAP_PCT: u8 = 60;
/// The repository map budget when the brief does not say.
pub const DEFAULT_MAP_TOKENS: u32 = 3_000;
/// The shell output cap when `policy.toml` does not say.
pub const DEFAULT_BASH_CAP: u64 = 64 * 1024;

/// The most of one session the reference check scans.
pub const MAX_HAYSTACK_BYTES: usize = 1 << 20;

/// The chars/3.5 estimate the rest of GovRun uses.
pub fn tokens_of_bytes(bytes: u64) -> u64 {
    bytes.saturating_mul(2).saturating_add(6) / 7
}

/// `30d`, `12h`, `2w`, `45m`, or a bare number of days.
pub fn parse_since(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (num, unit) = match s.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() => (&s[..i], c),
        _ => (s, 'd'),
    };
    let n: i64 = num
        .parse()
        .map_err(|_| format!("--since expects a number and a unit (30d, 12h, 2w), got `{s}`"))?;
    if n <= 0 {
        return Err(format!("--since must be positive, got `{s}`"));
    }
    let d = match unit {
        'm' => Duration::try_minutes(n),
        'h' => Duration::try_hours(n),
        'd' => Duration::try_days(n),
        'w' => Duration::try_weeks(n),
        _ => return Err(format!("--since unit must be m, h, d or w, got `{s}`")),
    };
    d.ok_or_else(|| format!("--since `{s}` is too large"))
}

/// One session log line, as much of it as `/learn` uses.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Start {
        model: String,
        window: u32,
        ts: Option<String>,
        /// The workspace the session ran in.
        cwd: String,
    },
    User {
        turn: u32,
        text: String,
    },
    /// One model response; `text` is every string it carried.
    Assistant {
        turn: u32,
        text: String,
    },
    Tool {
        turn: u32,
        tool: String,
        input: Value,
        input_summary: Option<String>,
        bytes: u64,
        spilled: bool,
        /// The one-line result summary the loop logged.
        summary: String,
        /// `allow`, `blocked`, `error`, `not run`, ...
        verdict: String,
    },
    Note {
        turn: u32,
        text: String,
    },
    Compaction {
        turn: u32,
        before: u64,
        after: u64,
        folded: u64,
        /// Entries dropped outright, when a report carries it.
        dropped: u64,
    },
    Issue {
        turn: u32,
        rule: String,
        file: String,
        fires: u32,
        guide: Option<String>,
    },
    End {
        turn: u32,
        /// Why the turn ended (`end_turn`, `interrupted`, ...).
        stop: String,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        /// Micro-dollars.
        cost: u64,
    },
    /// A context usage sample (`total` tokens of `window`), when a log
    /// carries one.
    ContextUsage {
        turn: u32,
        total: u64,
    },
}

fn u(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn turn(v: &Value) -> u32 {
    u32::try_from(u(v, "turn")).unwrap_or(u32::MAX)
}

fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(t) => out.push(t.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// One JSONL line; `None` for a torn line or an unknown kind.
pub fn parse_line(text: &str) -> Option<Line> {
    let v: Value = serde_json::from_str(text).ok()?;
    let kind = v.get("t")?.as_str()?;
    Some(match kind {
        "start" => Line::Start {
            model: s(&v, "model").unwrap_or_default(),
            window: u32::try_from(u(&v, "window")).unwrap_or(u32::MAX),
            ts: s(&v, "ts"),
            cwd: s(&v, "cwd").unwrap_or_default(),
        },
        "user" => Line::User {
            turn: turn(&v),
            text: s(&v, "text")?,
        },
        "assistant" => {
            let mut parts = Vec::new();
            if let Some(b) = v.get("blocks") {
                strings(b, &mut parts);
            }
            Line::Assistant {
                turn: turn(&v),
                text: parts.join("\n"),
            }
        }
        "tool" => Line::Tool {
            turn: turn(&v),
            tool: s(&v, "tool")?,
            input: v.get("input").cloned().unwrap_or(Value::Null),
            input_summary: s(&v, "input_summary"),
            bytes: u(&v, "bytes"),
            spilled: v.get("spill").is_some_and(|x| !x.is_null()),
            summary: s(&v, "summary").unwrap_or_default(),
            verdict: s(&v, "verdict").unwrap_or_default(),
        },
        "note" => Line::Note {
            turn: turn(&v),
            text: s(&v, "text")?,
        },
        "compaction" => {
            let r = v.get("report").cloned().unwrap_or(Value::Null);
            Line::Compaction {
                turn: turn(&v),
                before: u(&r, "before"),
                after: u(&r, "after"),
                folded: u(&r, "folded"),
                dropped: u(&r, "dropped"),
            }
        }
        "issue" => {
            let i = v.get("issue")?;
            let state = i.get("state").cloned().unwrap_or(Value::Null);
            Line::Issue {
                turn: turn(&v),
                rule: s(i, "rule")?,
                file: s(i, "file").unwrap_or_default(),
                fires: u32::try_from(u(&state, "fires")).unwrap_or(u32::MAX),
                guide: s(&state, "guide"),
            }
        }
        "end" => {
            let us = v.get("usage").cloned().unwrap_or(Value::Null);
            let c = v.get("cost").cloned().unwrap_or(Value::Null);
            Line::End {
                turn: turn(&v),
                stop: s(&v, "stop").unwrap_or_default(),
                input: u(&us, "input"),
                output: u(&us, "output"),
                cache_read: u(&us, "cache_read"),
                cache_write: u(&us, "cache_write"),
                cost: u(&c, "input")
                    .saturating_add(u(&c, "output"))
                    .saturating_add(u(&c, "cache_read"))
                    .saturating_add(u(&c, "cache_write")),
            }
        }
        "context_usage" => Line::ContextUsage {
            turn: turn(&v),
            total: u(&v, "total"),
        },
        _ => return None,
    })
}

/// One session log.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    /// The file stem.
    pub id: String,
    pub model: String,
    pub window: u32,
    pub started: Option<DateTime<Utc>>,
    pub lines: Vec<Line>,
}

impl Session {
    /// Parses a whole log's text.
    pub fn parse(id: &str, text: &str) -> Session {
        Session::from_lines(id, text.lines().filter_map(parse_line).collect())
    }

    /// Reads a log line by line, decoding each lossily, so one bad byte
    /// or one torn line drops that line and never the session.
    pub fn read(id: &str, reader: impl BufRead) -> Session {
        let lines = reader
            .split(b'\n')
            .map_while(Result::ok)
            .filter_map(|raw| parse_line(&String::from_utf8_lossy(&raw)))
            .collect();
        Session::from_lines(id, lines)
    }

    fn from_lines(id: &str, lines: Vec<Line>) -> Session {
        let mut model = String::new();
        let mut window = 0;
        let mut started = None;
        for l in &lines {
            if let Line::Start {
                model: m,
                window: w,
                ts,
                ..
            } = l
            {
                model.clone_from(m);
                window = *w;
                started = ts
                    .as_deref()
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|d| d.with_timezone(&Utc));
                break;
            }
        }
        Session {
            id: id.to_string(),
            model,
            window,
            started,
            lines,
        }
    }

    /// Model calls (assistant lines).
    pub fn calls(&self) -> u64 {
        self.lines
            .iter()
            .filter(|l| matches!(l, Line::Assistant { .. }))
            .count() as u64
    }

    /// (input incl. cache, output, cost) summed over the turns.
    pub fn usage(&self) -> (u64, u64, u64) {
        self.lines.iter().fold((0, 0, 0), |acc, l| match l {
            Line::End {
                input,
                output,
                cache_read,
                cache_write,
                cost,
                ..
            } => (
                acc.0 + input + cache_read + cache_write,
                acc.1 + output,
                acc.2 + cost,
            ),
            _ => acc,
        })
    }

    /// Average input tokens of one model call, the price of one extra
    /// correction round.
    pub fn avg_call_input(&self) -> u64 {
        let calls = self.calls();
        if calls == 0 {
            return 0;
        }
        self.usage().0 / calls
    }

    /// The largest context one call carried, as far as the log shows: a
    /// context usage sample, the size before a compaction, or a turn's
    /// input divided by its calls.
    pub fn peak_context(&self) -> u64 {
        let mut calls: BTreeMap<u32, u64> = BTreeMap::new();
        let mut peak = 0;
        for l in &self.lines {
            match l {
                Line::Assistant { turn, .. } => *calls.entry(*turn).or_default() += 1,
                Line::ContextUsage { total, .. } => peak = peak.max(*total),
                Line::Compaction { before, .. } => peak = peak.max(*before),
                _ => {}
            }
        }
        for l in &self.lines {
            if let Line::End {
                turn,
                input,
                cache_read,
                cache_write,
                ..
            } = l
            {
                let n = calls.get(turn).copied().unwrap_or(1).max(1);
                peak = peak.max((input + cache_read + cache_write) / n);
            }
        }
        peak
    }

    /// Everything the session said or asked for, lowercased, for
    /// reference checks.
    pub fn haystack(&self) -> String {
        let mut out = String::new();
        let full = |o: &String| o.len() >= MAX_HAYSTACK_BYTES;
        for l in &self.lines {
            let piece = match l {
                Line::User { text, .. }
                | Line::Assistant { text, .. }
                | Line::Note { text, .. } => text.clone(),
                Line::Tool {
                    input,
                    input_summary,
                    ..
                } => format!("{input} {}", input_summary.as_deref().unwrap_or("")),
                _ => continue,
            };
            out.push_str(&piece.to_lowercase());
            out.push('\n');
            if full(&out) {
                let mut cut = MAX_HAYSTACK_BYTES;
                while !out.is_char_boundary(cut) {
                    cut -= 1;
                }
                out.truncate(cut);
                break;
            }
        }
        out
    }
}

/// A live journal fact.
#[derive(Debug, Clone, PartialEq)]
pub struct FactRef {
    pub id: String,
    pub text: String,
    pub files: Vec<String>,
    pub ts: Option<DateTime<Utc>>,
}

/// A model the catalog offers.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelChoice {
    pub id: String,
    pub provider: String,
    pub window: u32,
    pub input_per_mtok: f64,
}

/// Everything the analysis reads.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    /// Oldest first.
    pub sessions: Vec<Session>,
    pub facts: Vec<FactRef>,
    pub brief: String,
    pub digest: String,
    pub soft_cap_pct: u8,
    pub map_tokens: u32,
    pub bash_cap: u64,
    /// `[model] model` in `policy.toml`, when set.
    pub policy_model: Option<String>,
    pub models: Vec<ModelChoice>,
    /// A hash of the files the analysis read (names, sizes, mtimes), so a
    /// saved report can tell when the history moved under it.
    pub fingerprint: String,
}

/// `name size mtime-nanos` for one input file.
fn stamp(name: &str, meta: Option<&fs::Metadata>) -> String {
    let (len, nanos) = meta.map_or((0, 0), |m| {
        let nanos = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        (m.len(), nanos)
    });
    format!("{name} {len} {nanos}")
}

fn fingerprint_of(stamps: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for s in stamps {
        h.update(s.as_bytes());
        h.update(b"\n");
    }
    h.finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn read_opt(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// Whether a trimmed brief line is a `/learn` block heading. It opens no
/// section of its own: the sections under it are read as usual.
pub fn is_learned_heading(line: &str) -> bool {
    line.starts_with(crate::apply::LEARNED_HEADING)
}

/// `map-tokens:` in the brief's `## Options`; the last one wins, as in
/// the brief parser.
fn brief_map_tokens(brief: &str) -> Option<u32> {
    let mut in_options = false;
    let mut found = None;
    for line in brief.lines() {
        let l = line.trim();
        if is_learned_heading(l) {
            in_options = false;
            continue;
        }
        if let Some(h) = l.strip_prefix("## ") {
            in_options = h.trim().eq_ignore_ascii_case("options");
            continue;
        }
        if in_options {
            let item = l.trim_start_matches("- ").trim_start_matches("* ");
            if let Some(v) = item.strip_prefix("map-tokens:") {
                if let Ok(n) = v.trim().parse() {
                    found = Some(n);
                }
            }
        }
    }
    found
}

/// Live facts from the journal's lines, read without the store (which
/// takes a lock file): the newest line per id wins, a retraction hides
/// its id, a line that supersedes another hides the other.
fn read_journal(path: &Path) -> Vec<FactRef> {
    let Ok(f) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut order: Vec<String> = Vec::new();
    let mut live: BTreeMap<String, govrun_memory::Journaled> = BTreeMap::new();
    for raw in BufReader::new(f).split(b'\n').map_while(Result::ok) {
        let Ok(j) =
            serde_json::from_str::<govrun_memory::Journaled>(&String::from_utf8_lossy(&raw))
        else {
            continue;
        };
        if let Some(old) = &j.supersedes {
            live.remove(old);
        }
        if j.retracted {
            live.remove(&j.id);
            continue;
        }
        if !live.contains_key(&j.id) {
            order.retain(|x| x != &j.id);
            order.push(j.id.clone());
        }
        live.insert(j.id.clone(), j);
    }
    order
        .into_iter()
        .filter_map(|id| live.remove(&id))
        .map(|j| FactRef {
            ts: DateTime::parse_from_rfc3339(&j.ts)
                .ok()
                .map(|d| d.with_timezone(&Utc)),
            id: j.id,
            text: j.text,
            files: j.files,
        })
        .collect()
}

/// The bundled catalog as [`ModelChoice`]s.
pub fn bundled_models() -> Vec<ModelChoice> {
    govrun_provider::Catalog::bundled()
        .iter()
        .map(|m| ModelChoice {
            id: m.id.clone(),
            provider: m.provider.clone(),
            window: m.context_window,
            input_per_mtok: m.input_per_mtok,
        })
        .collect()
}

impl Inputs {
    /// Reads the workspace's history: sessions started within `since` of
    /// `now` (all when `None`), live journal facts, the brief, the digest
    /// and the policy values `/learn` compares against.
    pub fn load(
        workspace: &Path,
        since: Option<Duration>,
        now: DateTime<Utc>,
    ) -> io::Result<Inputs> {
        let mut sessions = Vec::new();
        let mut stamps = Vec::new();
        let dir = workspace.join(SESSIONS_DIR);
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Ok(file) = fs::File::open(&path) else {
                    continue;
                };
                let meta = file.metadata().ok();
                let mut session = Session::read(id, BufReader::new(file));
                if session.started.is_none() {
                    session.started = meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .map(DateTime::<Utc>::from);
                }
                let floor = since.and_then(|d| now.checked_sub_signed(d));
                if let (Some(floor), Some(started)) = (floor, session.started) {
                    if started < floor {
                        continue;
                    }
                }
                stamps.push(stamp(&format!("session {id}"), meta.as_ref()));
                sessions.push(session);
            }
        }
        sessions.sort_by(|a, b| a.started.cmp(&b.started).then(a.id.cmp(&b.id)));

        let facts = read_journal(&workspace.join(JOURNAL_PATH));
        for rel in [BRIEF_PATH, POLICY_PATH, JOURNAL_PATH, DIGEST_PATH] {
            let meta = fs::metadata(workspace.join(rel)).ok();
            stamps.push(stamp(rel, meta.as_ref()));
        }
        stamps.sort();
        let fingerprint = fingerprint_of(&stamps);
        let brief = read_opt(&workspace.join(BRIEF_PATH));
        let policy = read_opt(&workspace.join(POLICY_PATH));
        let doc: Option<toml_edit::DocumentMut> = policy.parse().ok();
        let get = |table: &str, key: &str| -> Option<toml_edit::Item> {
            doc.as_ref()?.get(table)?.get(key).cloned()
        };
        let soft_cap_pct = get("model", "soft_cap_pct")
            .and_then(|i| i.as_integer())
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(DEFAULT_SOFT_CAP_PCT);
        let bash_cap = get("limits", "bash_output_cap")
            .and_then(|i| i.as_integer())
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(DEFAULT_BASH_CAP);
        let policy_model = get("model", "model").and_then(|i| i.as_str().map(str::to_string));
        Ok(Inputs {
            sessions,
            facts,
            map_tokens: brief_map_tokens(&brief).unwrap_or(DEFAULT_MAP_TOKENS),
            brief,
            digest: read_opt(&workspace.join(DIGEST_PATH)),
            soft_cap_pct,
            bash_cap,
            policy_model,
            models: bundled_models(),
            fingerprint,
        })
    }
}
