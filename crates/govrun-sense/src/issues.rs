//! The issue ledger: which rules the sensors keep reporting this session.
//!
//! A rule's first fire is corrected by the sensor message; its second fire
//! (same rule, any file) pins a one-line guide into the stable prefix; its
//! third pauses the turn so the user decides. A fire is one sensor round
//! that reported the rule, however many files it hit. Informational rules
//! (`formatted`, `timeout`) never count. At session end [`proposals`]
//! suggests brief rules; nothing is written to the brief automatically.
//!
//! [`proposals`]: IssueLedger::proposals

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::sensors::{Finding, INFORMATIONAL};

/// Fires of one rule before its guide is pinned.
pub const PIN_AT: u32 = 2;
/// Fires of one rule before the turn pauses.
pub const PAUSE_AT: u32 = 3;
/// Rounds a finding is remembered for: one that comes back within this
/// many rounds is not new.
pub const SEEN_ROUNDS: u32 = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub count: u32,
    pub first_turn: u32,
    pub last_turn: u32,
    pub promoted: bool,
}

/// Per rule, across files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleState {
    pub fires: u32,
    pub promoted: bool,
    pub paused: bool,
    /// The pinned guide line, once promoted.
    pub guide: Option<String>,
    /// Findings of this rule seen in the last [`SEEN_ROUNDS`] rounds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<Seen>,
}

/// One finding of a rule, as last seen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub file: String,
    pub line: Option<u32>,
    pub message: String,
    /// The sensor round it was last seen in.
    pub round: u32,
}

/// One persisted change: the session log's `issue` line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRecord {
    pub rule: String,
    /// Workspace-relative file, empty when the finding had none.
    pub file: String,
    pub issue: Issue,
    pub state: RuleState,
    /// The ledger's sensor round when this record was written.
    #[serde(default)]
    pub round: u32,
}

/// What the harness does after a sensor round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Escalation {
    /// Second fire: pin this one-line guide (`guide: <rule> · <text>`).
    Pin { rule: String, text: String },
    /// Third fire: pause the turn and show the user.
    Pause { rule: String },
}

/// A suggested brief rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub rule: String,
    pub text: String,
    pub count: u32,
}

#[derive(Debug, Clone, Default)]
pub struct IssueLedger {
    pub entries: HashMap<(String, String), Issue>,
    pub rules: BTreeMap<String, RuleState>,
    /// Sensor rounds observed this session.
    pub round: u32,
}

fn file_key(f: &Finding) -> String {
    f.file
        .as_ref()
        .map(|p| norm(&p.to_string_lossy()))
        .unwrap_or_default()
}

/// `/` separators, no leading `./`.
fn norm(p: &str) -> String {
    let p = p.replace('\\', "/");
    p.trim_start_matches("./").to_string()
}

/// `guide: <rule> · <hint or message>`
pub fn guide_text(f: &Finding) -> String {
    let what = f.hint.as_deref().unwrap_or(&f.message);
    format!("guide: {} · {}", f.rule, what)
}

impl IssueLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts one sensor round's findings at `turn`. A finding counts when
    /// its rule is not informational and it has no file, or its file is in
    /// `edited` (workspace-relative), or it is new since the previous round;
    /// so a warning that sits in an untouched file counts once at most.
    /// Returns the escalations (in rule order) and the records to persist.
    pub fn observe(
        &mut self,
        findings: &[Finding],
        edited: &[PathBuf],
        turn: u32,
    ) -> (Vec<Escalation>, Vec<IssueRecord>) {
        let edited: HashSet<String> = edited.iter().map(|p| norm(&p.to_string_lossy())).collect();
        self.round += 1;
        let round = self.round;
        let recent = |st: Option<&RuleState>, f: &Finding| {
            st.is_some_and(|st| {
                st.seen.iter().any(|s| {
                    s.file == file_key(f)
                        && s.line == f.line
                        && s.message == f.message
                        && round.saturating_sub(s.round) <= SEEN_ROUNDS
                })
            })
        };
        let counted: Vec<&Finding> = findings
            .iter()
            .filter(|f| !INFORMATIONAL.contains(&f.rule.as_str()))
            .filter(|f| {
                let file = file_key(f);
                file.is_empty() || edited.contains(&file) || !recent(self.rules.get(&f.rule), f)
            })
            .collect();
        // Remember this round's findings per rule; forget old ones.
        let before: BTreeMap<String, Vec<Seen>> = self
            .rules
            .iter()
            .map(|(r, s)| (r.clone(), s.seen.clone()))
            .collect();
        for f in findings
            .iter()
            .filter(|f| !INFORMATIONAL.contains(&f.rule.as_str()))
        {
            let st = self.rules.entry(f.rule.clone()).or_default();
            let file = file_key(f);
            match st
                .seen
                .iter_mut()
                .find(|s| s.file == file && s.line == f.line && s.message == f.message)
            {
                Some(s) => s.round = round,
                None => st.seen.push(Seen {
                    file,
                    line: f.line,
                    message: f.message.clone(),
                    round,
                }),
            }
        }
        for st in self.rules.values_mut() {
            st.seen
                .retain(|s| round.saturating_sub(s.round) < SEEN_ROUNDS);
        }
        let mut touched: BTreeSet<(String, String)> = BTreeSet::new();
        for f in &counted {
            let key = (f.rule.clone(), file_key(f));
            if !touched.insert(key.clone()) {
                continue;
            }
            let e = self.entries.entry(key).or_default();
            if e.count == 0 {
                e.first_turn = turn;
            }
            e.count += 1;
            e.last_turn = turn;
        }
        let mut escalations = Vec::new();
        let mut rules_fired: BTreeMap<String, &Finding> = BTreeMap::new();
        for f in &counted {
            rules_fired.entry(f.rule.clone()).or_insert(f);
        }
        for (rule, f) in &rules_fired {
            let st = self.rules.entry(rule.clone()).or_default();
            st.fires += 1;
            if st.fires >= PIN_AT && !st.promoted {
                st.promoted = true;
                let text = guide_text(f);
                st.guide = Some(text.clone());
                escalations.push(Escalation::Pin {
                    rule: rule.clone(),
                    text,
                });
            }
            if st.fires >= PAUSE_AT && !st.paused {
                st.paused = true;
                escalations.push(Escalation::Pause { rule: rule.clone() });
            }
        }
        for (rule, _) in &touched {
            let promoted = self.rules.get(rule).is_some_and(|s| s.promoted);
            for ((r, _), e) in self.entries.iter_mut() {
                if r == rule {
                    e.promoted = promoted;
                }
            }
        }
        let mut records: Vec<IssueRecord> = touched
            .iter()
            .map(|(rule, file)| IssueRecord {
                issue: self.entries[&(rule.clone(), file.clone())].clone(),
                state: self.rules.get(rule).cloned().unwrap_or_default(),
                rule: rule.clone(),
                file: file.clone(),
                round,
            })
            .collect();
        // Every rule whose seen list changed (new, refreshed or expired
        // findings) persists it, even when nothing counted: a record with
        // an empty issue (restore keeps only the rule state).
        let changed: Vec<String> = self
            .rules
            .iter()
            .filter(|(r, s)| before.get(*r) != Some(&s.seen))
            .map(|(r, _)| r.clone())
            .collect();
        for rule in changed {
            if touched.iter().any(|(r, _)| *r == rule) {
                continue;
            }
            records.push(IssueRecord {
                rule: rule.clone(),
                file: String::new(),
                issue: Issue::default(),
                state: self.rules.get(&rule).cloned().unwrap_or_default(),
                round,
            });
        }
        (escalations, records)
    }

    /// Rebuilds the ledger from persisted records; the last record per
    /// (rule, file) and per rule wins.
    pub fn restore<'a>(records: impl IntoIterator<Item = &'a IssueRecord>) -> IssueLedger {
        let mut l = IssueLedger::default();
        for r in records {
            if r.issue.count > 0 {
                l.entries
                    .insert((r.rule.clone(), r.file.clone()), r.issue.clone());
            }
            l.rules.insert(r.rule.clone(), r.state.clone());
            l.round = l.round.max(r.round);
        }
        l
    }

    /// Pinned guides, in rule order.
    pub fn guides(&self) -> Vec<(String, String)> {
        self.rules
            .iter()
            .filter_map(|(r, s)| s.guide.clone().map(|g| (r.clone(), g)))
            .collect()
    }

    /// Brief rules to suggest at session end: every rule that fired at
    /// least twice, most fires first.
    pub fn proposals(&self) -> Vec<Proposal> {
        let mut out: Vec<Proposal> = self
            .rules
            .iter()
            .filter(|(_, s)| s.fires >= PIN_AT)
            .map(|(r, s)| Proposal {
                rule: r.clone(),
                text: format!(
                    "- {}",
                    s.guide
                        .as_deref()
                        .and_then(|g| g.strip_prefix("guide: "))
                        .unwrap_or(r)
                ),
                count: s.fires,
            })
            .collect();
        out.sort_by(|a, b| b.count.cmp(&a.count).then(a.rule.cmp(&b.rule)));
        out
    }
}
