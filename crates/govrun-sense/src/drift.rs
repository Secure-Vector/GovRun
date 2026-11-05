//! `/gc`: drift between the harness and the repository, found by counting
//! only (no model call). Stale memory facts, brief rules no session ever
//! exercised, sensors that fail every run, guides the model kept
//! contradicting, and this session's brief proposals. Each item may carry a
//! proposal; nothing changes until the user accepts one, and an accepted
//! brief edit rewrites `.govrun/brief.md` atomically (temp file, rename).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use serde_json::Value;

use crate::brief::{BRIEF_PATH, Brief};
use crate::issues::Proposal;

/// How many recent sessions the counts look at.
pub const DRIFT_SESSIONS: usize = 5;

/// Bytes read from one session log, at most.
pub const SESSION_READ_MAX: u64 = 4 * 1024 * 1024;
/// Lines read from one session log, at most.
pub const SESSION_LINES_MAX: usize = 50_000;

/// The session logs under `.govrun/sessions`, newest first, at most `n`,
/// each as its parsed lines (unparsable lines are skipped). Only regular
/// files are read, each through a bounded reader (at most
/// [`SESSION_READ_MAX`] bytes and [`SESSION_LINES_MAX`] lines).
pub fn recent_sessions(ws: &Path, n: usize) -> Vec<Vec<Value>> {
    let dir = ws.join(".govrun").join("sessions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, String, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        // Regular files only: not a link to a device or a pipe.
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file()))
        .map(|p| {
            let t = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (t, p.to_string_lossy().to_string(), p)
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    files
        .into_iter()
        .take(n)
        .map(|(_, _, p)| read_bounded_lines(&p))
        .collect()
}

fn read_bounded_lines(p: &Path) -> Vec<Value> {
    use std::io::{BufRead, Read};
    let Ok(f) = std::fs::File::open(p) else {
        return Vec::new();
    };
    std::io::BufReader::new(f.take(SESSION_READ_MAX))
        .lines()
        .take(SESSION_LINES_MAX)
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
        .collect()
}

/// What kind of drift an item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftKind {
    StaleFact,
    UnusedRule,
    FailingSensor,
    ContradictedGuide,
    Proposal,
}

impl DriftKind {
    pub fn word(self) -> &'static str {
        match self {
            DriftKind::StaleFact => "stale fact",
            DriftKind::UnusedRule => "unused rule",
            DriftKind::FailingSensor => "failing sensor",
            DriftKind::ContradictedGuide => "contradicted guide",
            DriftKind::Proposal => "proposal",
        }
    }
}

/// A change the user may accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriftProposal {
    /// Retract a memory fact (the caller owns the memory store).
    RetractFact { id: String },
    /// Replace a brief line; `new: None` removes it.
    EditBriefLine { old: String, new: Option<String> },
    /// Add a line at the end of a brief section (created when missing).
    AddBriefLine { section: String, line: String },
    /// Remove a sensor's command from the brief.
    RemoveSensor { sensor: String },
}

impl DriftProposal {
    pub fn word(&self) -> String {
        match self {
            DriftProposal::RetractFact { .. } => "retract the fact".into(),
            DriftProposal::EditBriefLine { new: None, .. } => "remove the brief line".into(),
            DriftProposal::EditBriefLine { .. } => "edit the brief line".into(),
            DriftProposal::AddBriefLine { section, .. } => format!("add it to {section}"),
            DriftProposal::RemoveSensor { sensor } => format!("remove the {sensor} command"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftItem {
    pub kind: DriftKind,
    pub text: String,
    pub proposal: Option<DriftProposal>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriftReport {
    pub items: Vec<DriftItem>,
    /// The brief as it was when the report was collected; an accept is
    /// refused when the brief changed since (`/gc` again).
    pub brief_stamp: Option<BriefStamp>,
}

/// Length and modification time of the brief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BriefStamp {
    pub len: u64,
    pub modified: std::time::SystemTime,
}

/// The brief's stamp, `None` when there is no regular brief file.
pub fn brief_stamp(ws: &Path) -> Option<BriefStamp> {
    let m = std::fs::symlink_metadata(ws.join(BRIEF_PATH)).ok()?;
    if !m.file_type().is_file() {
        return None;
    }
    Some(BriefStamp {
        len: m.len(),
        modified: m.modified().ok()?,
    })
}

/// A memory fact whose files are gone (from the memory store's `stale`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleFact {
    pub id: String,
    pub text: String,
    pub files: Vec<String>,
}

impl DriftReport {
    /// One numbered line per item, the proposal after the arrow; or the
    /// single line `gc · nothing drifted`.
    pub fn lines(&self) -> Vec<String> {
        if self.items.is_empty() {
            return vec!["gc · nothing drifted".to_string()];
        }
        let mut out = vec![format!(
            "gc · {} item{} · accept each with y, skip with n",
            self.items.len(),
            if self.items.len() == 1 { "" } else { "s" }
        )];
        for (i, item) in self.items.iter().enumerate() {
            let fix = item
                .proposal
                .as_ref()
                .map(|p| format!(" → {}", p.word()))
                .unwrap_or_default();
            out.push(format!(
                "{:>2}  {} · {}{fix}",
                i + 1,
                item.kind.word(),
                item.text
            ));
        }
        out
    }
}

fn sensor_word(key: &str) -> Option<&'static str> {
    match key {
        "fmt" | "format" => Some("fmt"),
        "lint" => Some("lint"),
        "typecheck" | "check" => Some("typecheck"),
        "test" => Some("test"),
        _ => None,
    }
}

/// Collects the drift. `stale` comes from the memory store; `proposals`
/// from this session's issue ledger.
pub fn collect(ws: &Path, stale: &[StaleFact], proposals: &[Proposal]) -> DriftReport {
    let mut items = Vec::new();
    // 1  facts about files that are gone.
    for f in stale {
        items.push(DriftItem {
            kind: DriftKind::StaleFact,
            text: format!("{} (gone: {})", f.text, f.files.join(", ")),
            proposal: Some(DriftProposal::RetractFact { id: f.id.clone() }),
        });
    }

    let sessions = recent_sessions(ws, DRIFT_SESSIONS);
    let brief = Brief::load(ws).ok().flatten();
    let brief_text = std::fs::read_to_string(ws.join(BRIEF_PATH)).unwrap_or_default();

    // Rule names each session exercised: issue rules and sensor findings.
    let mut exercised: BTreeSet<String> = BTreeSet::new();
    // Per sensor: (sessions it ran in, sessions where every run failed).
    let mut sensor_runs: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    // Per rule: sessions where it fired three times or more, and its guide.
    let mut contradicted: BTreeMap<String, (usize, Option<String>)> = BTreeMap::new();
    for s in &sessions {
        let mut ran: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let mut fired3: BTreeMap<String, Option<String>> = BTreeMap::new();
        for line in s {
            match line["t"].as_str() {
                Some("issue") => {
                    let rule = line["issue"]["rule"].as_str().unwrap_or("").to_string();
                    exercised.insert(rule.to_ascii_lowercase());
                    let fires = line["issue"]["state"]["fires"].as_u64().unwrap_or(0);
                    if fires >= 3 {
                        let guide = line["issue"]["state"]["guide"].as_str().map(str::to_string);
                        fired3.insert(rule, guide);
                    }
                }
                Some("sensor") => {
                    let name = line["sensor"].as_str().unwrap_or("").to_string();
                    let e = ran.entry(name).or_default();
                    e.0 += 1;
                    if line["failed"].as_bool().unwrap_or(false) {
                        e.1 += 1;
                    }
                    for r in line["rules"].as_array().into_iter().flatten() {
                        if let Some(r) = r.as_str() {
                            exercised.insert(r.to_ascii_lowercase());
                        }
                    }
                }
                _ => {}
            }
        }
        for (name, (runs, failed)) in ran {
            let e = sensor_runs.entry(name).or_default();
            e.0 += 1;
            if runs > 0 && failed == runs {
                e.1 += 1;
            }
        }
        for (rule, guide) in fired3 {
            let e = contradicted.entry(rule).or_default();
            e.0 += 1;
            if guide.is_some() {
                e.1 = guide;
            }
        }
    }

    // 2  brief rules no recent session exercised (only with enough history).
    if sessions.len() >= DRIFT_SESSIONS
        && let Some(b) = &brief
    {
        let structure: Vec<String> = brief_text
            .lines()
            .map(str::trim)
            .filter(|l| {
                ["- max-file-lines:", "- no-import:", "- boundary:"]
                    .iter()
                    .any(|p| l.starts_with(p))
            })
            .map(|l| l.trim_start_matches("- ").to_string())
            .collect();
        let used = |rule: &str| {
            let r = rule.to_ascii_lowercase();
            exercised
                .iter()
                .any(|e| !e.is_empty() && (r.contains(e.as_str()) || e.contains(r.as_str())))
        };
        for rule in b.rules.iter().chain(structure.iter()) {
            let key = rule.split(':').next().unwrap_or(rule);
            if used(rule) || used(key) {
                continue;
            }
            items.push(DriftItem {
                kind: DriftKind::UnusedRule,
                text: format!("never exercised in the last {DRIFT_SESSIONS} sessions: {rule}"),
                proposal: Some(DriftProposal::EditBriefLine {
                    old: format!("- {rule}"),
                    new: None,
                }),
            });
        }
    }

    // 3  sensors that failed every run, in at least two sessions and in
    //    every session they ran.
    for (sensor, (sessions_ran, all_failed)) in &sensor_runs {
        if *sessions_ran >= 2 && all_failed == sessions_ran {
            items.push(DriftItem {
                kind: DriftKind::FailingSensor,
                text: format!(
                    "{sensor} failed every run in {sessions_ran} sessions (missing command, or output it cannot read)"
                ),
                proposal: Some(DriftProposal::RemoveSensor {
                    sensor: sensor.clone(),
                }),
            });
        }
    }

    // 4  guides the model contradicted: a rule at three fires in two or
    //    more sessions becomes an explicit brief rule.
    let mut proposed: BTreeSet<String> = BTreeSet::new();
    for (rule, (n, guide)) in &contradicted {
        if *n < 2 {
            continue;
        }
        let text = guide
            .as_deref()
            .and_then(|g| g.strip_prefix("guide: "))
            .unwrap_or(rule);
        proposed.insert(rule.clone());
        items.push(DriftItem {
            kind: DriftKind::ContradictedGuide,
            text: format!("{rule} reached three fires in {n} sessions"),
            proposal: Some(DriftProposal::AddBriefLine {
                section: "Rules".into(),
                line: format!("- {text}"),
            }),
        });
    }

    // 5  this session's proposals.
    for p in proposals {
        if proposed.contains(&p.rule) {
            continue;
        }
        items.push(DriftItem {
            kind: DriftKind::Proposal,
            text: format!("{} fired {} times this session", p.rule, p.count),
            proposal: Some(DriftProposal::AddBriefLine {
                section: "Rules".into(),
                line: p.text.clone(),
            }),
        });
    }
    DriftReport {
        items,
        brief_stamp: brief_stamp(ws),
    }
}

/// The `/gc` lines for a workspace, with no memory store or ledger at
/// hand (the pane passes those through [`collect`] when it has them).
pub fn gc_lines(ws: &Path) -> Vec<String> {
    collect(ws, &[], &[]).lines()
}

/// Applies an accepted brief proposal to `.govrun/brief.md`. `Ok(false)`
/// for a proposal that is not a brief edit (a fact retraction) or a line
/// that is no longer there; only the one line changes.
pub fn apply(ws: &Path, proposal: &DriftProposal) -> io::Result<bool> {
    // Never through a link: `.govrun` is a real folder and the brief a
    // regular file in the workspace.
    let path = crate::checks::guarded_brief_path(ws, false)?;
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "there is no brief · nothing changed",
        ));
    }
    if let DriftProposal::AddBriefLine { line, .. }
    | DriftProposal::EditBriefLine {
        new: Some(line), ..
    } = proposal
        && line.contains(['\n', '\r'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a brief line cannot span lines · nothing changed",
        ));
    }
    let text = std::fs::read_to_string(&path)?;
    let trailing = text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    // Lines inside `<!-- -->` comments or code fences are never the
    // brief's own lines: no edit reads or lands there.
    let live = live_lines(&lines);
    // Whatever the edit writes is secret-redacted.
    let proposal = &redacted_proposal(proposal);
    let changed = match proposal {
        DriftProposal::RetractFact { .. } => false,
        DriftProposal::EditBriefLine { old, new } => {
            match (0..lines.len()).find(|i| live[*i] && lines[*i].trim() == old.trim()) {
                Some(i) => {
                    match new {
                        Some(n) => lines[i] = n.clone(),
                        None => {
                            lines.remove(i);
                        }
                    }
                    true
                }
                None => false,
            }
        }
        DriftProposal::AddBriefLine { section, line } => {
            let head = format!("## {section}");
            let is_head = |i: usize| live[i] && lines[i].trim_start().starts_with("## ");
            match (0..lines.len())
                .find(|i| live[*i] && lines[*i].trim().eq_ignore_ascii_case(&head))
            {
                Some(h) => {
                    let end = (h + 1..lines.len())
                        .find(|i| is_head(*i))
                        .unwrap_or(lines.len());
                    // After the section's last non-empty line that leaves
                    // no fence or comment open (a closing fence counts).
                    let open = open_after(&lines);
                    let last = (h + 1..end)
                        .rev()
                        .find(|i| !lines[*i].trim().is_empty() && !open[*i])
                        .map_or(h + 1, |i| i + 1);
                    lines.insert(last, line.clone());
                }
                None => {
                    // A fence or comment still open at the end would
                    // swallow the new section.
                    if open_after(&lines).last().copied().unwrap_or(false) {
                        return Ok(false);
                    }
                    lines.push(String::new());
                    lines.push(head);
                    lines.push(String::new());
                    lines.push(line.clone());
                }
            }
            true
        }
        DriftProposal::RemoveSensor { sensor } => {
            let mut in_commands = false;
            let mut hit = None;
            for (i, l) in lines.iter().enumerate() {
                if !live[i] {
                    continue;
                }
                let t = l.trim();
                if let Some(h) = t.strip_prefix("## ") {
                    in_commands = h.trim().eq_ignore_ascii_case("commands");
                    continue;
                }
                // `- test: …`, `* test: …`, `` `test: …` `` or a bare
                // `test: …`: every form the parser reads.
                if in_commands
                    && let Some((k, _)) = crate::brief::item(t).split_once(':')
                    && sensor_word(&k.trim().to_ascii_lowercase()) == Some(sensor.as_str())
                {
                    hit = Some(i);
                    break;
                }
            }
            match hit {
                Some(i) => {
                    lines.remove(i);
                    true
                }
                None => false,
            }
        }
    };
    if changed {
        let mut out = lines.join("\n");
        if trailing {
            out.push('\n');
        }
        govrun_core::fsutil::write_atomic(&path, &out)?;
    }
    Ok(changed)
}

/// The proposal with every line it would write secret-redacted.
fn redacted_proposal(p: &DriftProposal) -> DriftProposal {
    let r = |t: &str| crate::parse::redacted(t);
    match p {
        DriftProposal::EditBriefLine { old, new } => DriftProposal::EditBriefLine {
            old: old.clone(),
            new: new.as_deref().map(r),
        },
        DriftProposal::AddBriefLine { section, line } => DriftProposal::AddBriefLine {
            section: r(section),
            line: r(line),
        },
        other => other.clone(),
    }
}

/// Per line: whether a code fence or an HTML comment is still open after
/// it (a line inserted right after an open one would not be read).
fn open_after(lines: &[String]) -> Vec<bool> {
    let mut out = Vec::with_capacity(lines.len());
    let (mut fenced, mut comment) = (false, false);
    for l in lines {
        let t = l.trim();
        if t.starts_with("```") && !comment {
            fenced = !fenced;
        } else if !fenced && (comment || t.starts_with("<!--")) {
            comment = !t.contains("-->");
        }
        out.push(fenced || comment);
    }
    out
}

/// Which brief lines are the brief's own: false for lines inside an HTML
/// comment or a code fence.
fn live_lines(lines: &[String]) -> Vec<bool> {
    let mut out = Vec::with_capacity(lines.len());
    let (mut fenced, mut comment) = (false, false);
    for l in lines {
        let t = l.trim();
        if t.starts_with("```") {
            fenced = !fenced;
            out.push(false);
            continue;
        }
        if fenced {
            out.push(false);
            continue;
        }
        if comment || t.starts_with("<!--") {
            comment = !t.contains("-->");
            out.push(false);
            continue;
        }
        out.push(true);
    }
    out
}

impl DriftReport {
    /// Applies item `index` (0-based) after checking that the brief did
    /// not change since the report was collected; then takes the new
    /// stamp, so the next accept of the same list still works.
    pub fn accept(&mut self, ws: &Path, index: usize) -> io::Result<bool> {
        let Some(p) = self.items.get(index).and_then(|i| i.proposal.clone()) else {
            return Ok(false);
        };
        if matches!(p, DriftProposal::RetractFact { .. }) {
            return Ok(false);
        }
        if brief_stamp(ws) != self.brief_stamp {
            return Err(io::Error::other(
                "the brief changed since /gc looked · run /gc again",
            ));
        }
        let changed = apply(ws, &p)?;
        self.brief_stamp = brief_stamp(ws);
        Ok(changed)
    }
}
