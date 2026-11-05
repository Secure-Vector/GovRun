//! Writing selected proposals. Only files under `.govrun/` change: the
//! brief (appended under a `## Learned` heading, user lines never
//! rewritten), `policy.toml` (through `toml_edit`, comments kept, replaced
//! atomically) and the memory journal (through `JournalStore`).

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use chrono::{NaiveDate, Utc};
use govrun_agent::{Fact, FactKind, SessionLine, SessionLog};
use govrun_core::EventKind;
use govrun_memory::JournalStore;
use serde::{Deserialize, Serialize};

use crate::analyse::Learner;
use crate::input::{BRIEF_PATH, POLICY_PATH, SESSIONS_DIR, tokens_of_bytes};
use crate::report::{Proposal, Report};

/// The heading every applied block starts with, before `<date>)`.
pub const LEARNED_HEADING: &str = "## Learned (govrun /learn, ";

/// The agent name journal facts written by `/learn` carry.
const LEARN_AGENT: &str = "learn";

/// One applied proposal, by its number in the table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedItem {
    pub number: usize,
    pub what: String,
}

/// A selected proposal that was not applied, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    pub number: usize,
    pub reason: String,
}

/// What [`Learner::apply`] did.
#[derive(Debug, Clone, Default)]
pub struct Applied {
    pub applied: Vec<AppliedItem>,
    pub skipped: Vec<Skipped>,
    /// One `GuideApplied { source: "learn", tokens }` per brief change,
    /// for the caller to emit on its audit stream.
    pub events: Vec<EventKind>,
    /// Files written.
    pub files: Vec<PathBuf>,
}

impl Applied {
    pub fn is_empty(&self) -> bool {
        self.applied.is_empty()
    }

    /// The session log note listing what was applied.
    pub fn note_text(&self) -> String {
        if self.applied.is_empty() {
            return "/learn applied nothing".to_string();
        }
        let items: Vec<String> = self
            .applied
            .iter()
            .map(|a| format!("{}. {}", a.number, a.what))
            .collect();
        format!("/learn applied: {}", items.join("; "))
    }

    /// One line per applied or skipped item, for the CLI and transcript.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for a in &self.applied {
            out.push_str(&format!("applied {}. {}\n", a.number, a.what));
        }
        for s in &self.skipped {
            out.push_str(&format!("skipped {}. {}\n", s.number, s.reason));
        }
        if out.is_empty() {
            out.push_str("nothing selected\n");
        }
        out
    }
}

fn refuse(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg)
}

/// The absolute path of `rel` when it is a plain path under the
/// workspace's `.govrun/` and nothing on the way is a symlink; an error
/// otherwise. Creates `.govrun/` when missing.
pub fn guard_path(workspace: &Path, rel: &str) -> io::Result<PathBuf> {
    let p = Path::new(rel);
    let mut comps = p.components();
    let first_ok = matches!(comps.next(), Some(Component::Normal(c)) if c == ".govrun");
    if !first_ok
        || !comps.clone().all(|c| matches!(c, Component::Normal(_)))
        || comps.next().is_none()
    {
        return Err(refuse(format!(
            "/learn writes only under .govrun/, not {rel}"
        )));
    }
    let ws = workspace.canonicalize()?;
    let root = ws.join(".govrun");
    match fs::symlink_metadata(&root) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err(refuse(format!(
                "{} is not a plain folder, /learn will not write through it",
                root.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir_all(&root)?,
        Err(e) => return Err(e),
    }
    let target = ws.join(p);
    let mut walk = ws.clone();
    for c in p.components() {
        walk.push(c);
        if let Ok(m) = fs::symlink_metadata(&walk) {
            if m.file_type().is_symlink() {
                return Err(refuse(format!(
                    "{} is a symlink, /learn will not write through it",
                    walk.display()
                )));
            }
        }
    }
    if !target.starts_with(&root) {
        return Err(refuse(format!("{rel} is outside .govrun/")));
    }
    Ok(target)
}

/// `path` must already be checked with [`guard_path`]: this function
/// does not confine it, it only refuses to follow a symlink at the temp
/// name.
///
/// Writes `text` to `path` through a fresh temp file beside it: a random
/// name, created exclusively (`create_new`, and `O_NOFOLLOW` on unix), so
/// a planted file or symlink at the temp name is never followed, then
/// renamed over `path` (a replacing rename on every platform).
pub fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let tmp = path.with_file_name(format!(
        ".{name}.{}.learn.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    write_via(&tmp, path, text)
}

fn write_via(tmp: &Path, path: &Path, text: &str) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let mut f = opts.open(tmp)?;
    let res = f
        .write_all(text.as_bytes())
        .and_then(|()| f.sync_data())
        .and_then(|()| {
            drop(f);
            fs::rename(tmp, path)
        });
    if res.is_err() {
        let _ = fs::remove_file(tmp);
    }
    res
}

/// Every line inside learned blocks, as (lowercase section, trimmed line).
pub(crate) fn learned_lines(brief: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut section = String::new();
    for line in brief.lines() {
        let l = line.trim();
        if l.starts_with(LEARNED_HEADING) {
            in_block = true;
            section.clear();
            continue;
        }
        if let Some(h) = l.strip_prefix("## ") {
            let h = h.trim().to_ascii_lowercase();
            if !matches!(h.as_str(), "rules" | "commands" | "never touch" | "options") {
                in_block = false;
            }
            section = h;
            continue;
        }
        if in_block && !l.is_empty() {
            out.push((section.clone(), l.to_string()));
        }
    }
    out
}

/// Learned rule lines in the brief: (date of the block, sensor rule, the
/// line). A block runs from a `## Learned` heading to the next heading
/// that is not one of the sections `/learn` writes.
pub(crate) fn learned_rule_lines(brief: &str) -> Vec<(Option<NaiveDate>, String, String)> {
    let mut out = Vec::new();
    let mut date: Option<Option<NaiveDate>> = None;
    let mut in_rules = false;
    for line in brief.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix(LEARNED_HEADING) {
            let d = rest.trim_end_matches(')').trim();
            date = Some(NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
            in_rules = false;
            continue;
        }
        if let Some(h) = l.strip_prefix("## ") {
            let h = h.trim().to_ascii_lowercase();
            if !matches!(h.as_str(), "rules" | "commands" | "never touch" | "options") {
                date = None;
            }
            in_rules = h == "rules";
            continue;
        }
        let (Some(d), true) = (date, in_rules) else {
            continue;
        };
        if let Some(item) = l.strip_prefix("- ") {
            if let Some((rule, _)) = item.split_once(" · ") {
                if !rule.is_empty() && !rule.contains(' ') {
                    out.push((d, rule.to_string(), l.to_string()));
                }
            }
        }
    }
    out
}

/// Removes learned lines for `rule`; the count removed.
fn unpin(brief: &str, rule: &str) -> (String, usize) {
    let targets: BTreeSet<String> = learned_rule_lines(brief)
        .into_iter()
        .filter(|(_, r, _)| r == rule)
        .map(|(_, _, l)| l)
        .collect();
    if targets.is_empty() {
        return (brief.to_string(), 0);
    }
    // Only lines inside learned blocks match: walk again with the same
    // block tracking so an identical user line elsewhere stays.
    let mut out = Vec::new();
    let mut removed = 0;
    let mut in_block = false;
    let mut in_rules = false;
    for line in brief.split_inclusive('\n') {
        let l = line.trim();
        if l.starts_with(LEARNED_HEADING) {
            in_block = true;
            in_rules = false;
        } else if let Some(h) = l.strip_prefix("## ") {
            let h = h.trim().to_ascii_lowercase();
            if !matches!(h.as_str(), "rules" | "commands" | "never touch" | "options") {
                in_block = false;
            }
            in_rules = h == "rules";
        } else if in_block && in_rules && targets.contains(l) {
            removed += 1;
            continue;
        }
        out.push(line);
    }
    (out.concat(), removed)
}

#[derive(Default)]
struct BriefAdd {
    rules: Vec<String>,
    commands: Vec<(String, String)>,
    never: Vec<String>,
    options: Vec<(String, String)>,
}

impl BriefAdd {
    fn is_empty(&self) -> bool {
        self.rules.is_empty()
            && self.commands.is_empty()
            && self.never.is_empty()
            && self.options.is_empty()
    }

    /// Drops lines a learned block already has; the (number, line) pairs
    /// dropped.
    fn dedupe(&mut self, brief: &str, items: &mut Vec<(usize, String, String)>) -> Vec<usize> {
        let have = learned_lines(brief);
        let has = |sec: &str, line: String| have.iter().any(|(s, l)| s == sec && *l == line);
        let mut gone = Vec::new();
        let mut keep_rules = Vec::new();
        let mut keep_cmds = Vec::new();
        let mut keep_never = Vec::new();
        let mut keep_opts = Vec::new();
        for (n, _, line) in items.iter() {
            let n = *n;
            let dup = if let Some(r) = self.rules.iter().find(|r| *r == line) {
                let d = has("rules", format!("- {r}")) || keep_rules.contains(r);
                if !d {
                    keep_rules.push(r.clone());
                }
                d
            } else if let Some(c) = self
                .commands
                .iter()
                .find(|(a, b)| format!("{a}: {b}") == *line)
            {
                let d = has("commands", format!("- {line}")) || keep_cmds.contains(c);
                if !d {
                    keep_cmds.push(c.clone());
                }
                d
            } else if let Some(g) = self.never.iter().find(|g| *g == line) {
                let d = has("never touch", format!("- `{g}`")) || keep_never.contains(g);
                if !d {
                    keep_never.push(g.clone());
                }
                d
            } else if let Some(o) = self
                .options
                .iter()
                .find(|(a, b)| format!("{a}: {b}") == *line)
            {
                let d = has("options", format!("- {line}")) || keep_opts.contains(o);
                if !d {
                    keep_opts.push(o.clone());
                }
                d
            } else {
                false
            };
            if dup {
                gone.push(n);
            }
        }
        items.retain(|(n, ..)| !gone.contains(n));
        self.rules = keep_rules;
        self.commands = keep_cmds;
        self.never = keep_never;
        self.options = keep_opts;
        gone
    }

    fn block(&self, date: NaiveDate) -> String {
        let mut b = format!("{LEARNED_HEADING}{date})\n");
        if !self.rules.is_empty() {
            b.push_str("\n## Rules\n");
            for r in &self.rules {
                b.push_str(&format!("- {r}\n"));
            }
        }
        if !self.commands.is_empty() {
            b.push_str("\n## Commands\n");
            for (n, c) in &self.commands {
                b.push_str(&format!("- {n}: {c}\n"));
            }
        }
        if !self.never.is_empty() {
            b.push_str("\n## Never touch\n");
            for g in &self.never {
                b.push_str(&format!("- `{g}`\n"));
            }
        }
        if !self.options.is_empty() {
            b.push_str("\n## Options\n");
            for (k, v) in &self.options {
                b.push_str(&format!("- {k}: {v}\n"));
            }
        }
        b
    }
}

fn toml_value(v: &str) -> toml_edit::Item {
    match v.parse::<i64>() {
        Ok(n) => toml_edit::value(n),
        Err(_) => toml_edit::value(v),
    }
}

/// Sets `key`, keeping the comment above an existing key and its spacing.
fn set_keeping_decor(t: &mut dyn toml_edit::TableLike, key: &str, value: &str) {
    let new = toml_value(value);
    match t.get_mut(key) {
        Some(item) => {
            let decor = item.as_value().map(|v| v.decor().clone());
            *item = new;
            if let (Some(d), Some(v)) = (decor, item.as_value_mut()) {
                *v.decor_mut() = d;
            }
        }
        None => {
            t.insert(key, new);
        }
    }
}

fn guide_event(text: &str) -> EventKind {
    EventKind::GuideApplied {
        source: "learn".to_string(),
        tokens: u32::try_from(tokens_of_bytes(text.len() as u64)).unwrap_or(u32::MAX),
    }
}

impl Learner {
    /// Applies the proposals numbered `selected` (1-based, as the table
    /// numbers them). Nothing outside `.govrun/` is written; a workspace
    /// whose `.govrun` escapes it is refused before anything is written.
    pub fn apply(report: &Report, selected: &[usize], workspace: &Path) -> io::Result<Applied> {
        Self::apply_dated(report, selected, workspace, Utc::now().date_naive())
    }

    /// [`Learner::apply`] with the date of the `## Learned` heading given.
    pub fn apply_dated(
        report: &Report,
        selected: &[usize],
        workspace: &Path,
        date: NaiveDate,
    ) -> io::Result<Applied> {
        let mut done = Applied::default();
        let picks: BTreeSet<usize> = selected.iter().copied().collect();
        if picks.is_empty() {
            return Ok(done);
        }
        let brief_path = guard_path(workspace, BRIEF_PATH)?;
        let policy_path = guard_path(workspace, POLICY_PATH)?;
        guard_path(workspace, ".govrun/memory/journal.jsonl")?;

        let mut add = BriefAdd::default();
        let mut add_items: Vec<(usize, String, String)> = Vec::new();
        let mut unpins: Vec<(usize, String)> = Vec::new();
        let mut policy: Vec<(usize, String, String, String)> = Vec::new();
        let mut mem_add: Vec<(usize, String)> = Vec::new();
        let mut mem_prune: Vec<(usize, String)> = Vec::new();

        for &n in &picks {
            let Some(f) = n.checked_sub(1).and_then(|i| report.findings.get(i)) else {
                done.skipped.push(Skipped {
                    number: n,
                    reason: "no such finding".to_string(),
                });
                continue;
            };
            if !crate::clean::safe_proposal(&f.proposal) {
                done.skipped.push(Skipped {
                    number: n,
                    reason: "unsafe text, not written".to_string(),
                });
                continue;
            }
            match &f.proposal {
                Proposal::BriefRule(t) => {
                    add.rules.push(t.clone());
                    add_items.push((n, format!("brief rule \"{t}\""), t.clone()));
                }
                Proposal::BriefCommand { name, cmd } => {
                    add.commands.push((name.clone(), cmd.clone()));
                    let line = format!("{name}: {cmd}");
                    add_items.push((n, format!("brief command {line}"), line));
                }
                Proposal::NeverTouch(g) => {
                    add.never.push(g.clone());
                    add_items.push((n, format!("never touch {g}"), g.clone()));
                }
                Proposal::Limit { key, value } => match key.split_once('.') {
                    Some(("options", k)) => {
                        add.options.push((k.to_string(), value.clone()));
                        let line = format!("{k}: {value}");
                        add_items.push((n, format!("brief option {line}"), line));
                    }
                    Some((t @ ("limits" | "model"), k)) => {
                        policy.push((n, t.to_string(), k.to_string(), value.clone()));
                    }
                    _ => done.skipped.push(Skipped {
                        number: n,
                        reason: format!("unknown limit {key}"),
                    }),
                },
                Proposal::DefaultModel(m) => {
                    policy.push((n, "model".to_string(), "model".to_string(), m.clone()));
                }
                Proposal::MemoryAdd(t) => mem_add.push((n, t.clone())),
                Proposal::MemoryPrune(id) => mem_prune.push((n, id.clone())),
                Proposal::Unpin(r) => unpins.push((n, r.clone())),
            }
        }

        // The brief.
        if !add.is_empty() || !unpins.is_empty() {
            let mut text = fs::read_to_string(&brief_path).unwrap_or_default();
            let mut changed = false;
            for (n, rule) in &unpins {
                let (next, removed) = unpin(&text, rule);
                if removed == 0 {
                    done.skipped.push(Skipped {
                        number: *n,
                        reason: format!("no learned line for {rule}"),
                    });
                    continue;
                }
                text = next;
                changed = true;
                done.events.push(EventKind::GuideApplied {
                    source: "learn".to_string(),
                    tokens: 0,
                });
                done.applied.push(AppliedItem {
                    number: *n,
                    what: format!("unpinned learned rule {rule}"),
                });
            }
            for n in add.dedupe(&text, &mut add_items) {
                done.skipped.push(Skipped {
                    number: n,
                    reason: "already learned".to_string(),
                });
            }
            if !add.is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&add.block(date));
                changed = true;
                for (n, what, line) in &add_items {
                    done.events.push(guide_event(line));
                    done.applied.push(AppliedItem {
                        number: *n,
                        what: what.clone(),
                    });
                }
            }
            if changed {
                write_atomic(&brief_path, &text)?;
                done.files.push(brief_path.clone());
            }
        }

        // policy.toml.
        if !policy.is_empty() {
            let text = fs::read_to_string(&policy_path).unwrap_or_default();
            match text.parse::<toml_edit::DocumentMut>() {
                Err(e) => {
                    for (n, ..) in &policy {
                        done.skipped.push(Skipped {
                            number: *n,
                            reason: format!("policy.toml does not parse: {e}"),
                        });
                    }
                }
                Ok(mut doc) => {
                    for (n, table, key, value) in &policy {
                        if !doc.contains_key(table) {
                            doc[table.as_str()] = toml_edit::table();
                        }
                        let Some(t) = doc[table.as_str()].as_table_like_mut() else {
                            done.skipped.push(Skipped {
                                number: *n,
                                reason: format!("[{table}] in policy.toml is not a table"),
                            });
                            continue;
                        };
                        set_keeping_decor(t, key, value);
                        done.applied.push(AppliedItem {
                            number: *n,
                            what: format!("policy [{table}] {key} = {value}"),
                        });
                    }
                    write_atomic(&policy_path, &doc.to_string())?;
                    done.files.push(policy_path.clone());
                }
            }
        }

        // The journal.
        if !mem_add.is_empty() || !mem_prune.is_empty() {
            let store = JournalStore::open(workspace, LEARN_AGENT, &format!("learn-{date}"))?;
            for (n, text) in &mem_add {
                let r = store.append(&[Fact {
                    kind: FactKind::Preference,
                    text: text.clone(),
                    files: Vec::new(),
                    confidence: 0.7,
                    source: LEARN_AGENT.to_string(),
                }])?;
                if r.added == 1 {
                    done.applied.push(AppliedItem {
                        number: *n,
                        what: format!("remembered \"{text}\""),
                    });
                } else {
                    done.skipped.push(Skipped {
                        number: *n,
                        reason: if r.refused > 0 {
                            "the journal refused the fact".to_string()
                        } else {
                            "already in the journal".to_string()
                        },
                    });
                }
            }
            for (n, id) in &mem_prune {
                if store.retract(id)? {
                    done.applied.push(AppliedItem {
                        number: *n,
                        what: format!("retracted fact {id}"),
                    });
                } else {
                    done.skipped.push(Skipped {
                        number: *n,
                        reason: format!("fact {id} is not live"),
                    });
                }
            }
            done.files
                .push(workspace.join(".govrun/memory/journal.jsonl"));
        }

        done.applied.sort_by_key(|a| a.number);
        done.skipped.sort_by_key(|s| s.number);
        Ok(done)
    }

    /// Appends a `note` line to session `session_id`'s log at `turn`
    /// listing what `applied` changed.
    pub fn log_note(
        workspace: &Path,
        session_id: &str,
        turn: u32,
        applied: &Applied,
    ) -> io::Result<()> {
        let rel = format!("{SESSIONS_DIR}/{session_id}.jsonl");
        let path = guard_path(workspace, &rel)?;
        // The writer's lock: shared when this process has the session
        // open (the pane's `/learn`), refused while another govrun has it.
        SessionLog::open_shared(&path)?.append(&SessionLine::Note {
            turn,
            text: applied.note_text(),
        })
    }
}

/// Where every run saves its report, so `--apply` numbers mean what the
/// user saw.
pub const SAVED_PATH: &str = ".govrun/learn.json";

/// A report with the fingerprint of the history it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub fingerprint: String,
    pub report: Report,
}

/// Saves `report` to `.govrun/learn.json`.
pub fn save_report(workspace: &Path, fingerprint: &str, report: &Report) -> io::Result<()> {
    let path = guard_path(workspace, SAVED_PATH)?;
    let saved = Saved {
        fingerprint: fingerprint.to_string(),
        report: report.clone(),
    };
    let text = serde_json::to_string_pretty(&saved).map_err(io::Error::other)?;
    write_atomic(&path, &text)
}

/// The saved report, `None` when there is none or it does not parse.
pub fn load_saved(workspace: &Path) -> Option<Saved> {
    let text = fs::read_to_string(workspace.join(SAVED_PATH)).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_planted_symlink_at_the_temp_name_is_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let victim = d.path().join("victim.txt");
        fs::write(&victim, "keep").unwrap();
        let tmp = d.path().join(".brief.md.x.learn.tmp");
        std::os::unix::fs::symlink(&victim, &tmp).unwrap();
        let target = d.path().join("brief.md");
        assert!(write_via(&tmp, &target, "evil").is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
        assert!(!target.exists());
    }
}
