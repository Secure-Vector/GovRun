//! Behaviour rules: a fixed trigger on what the agent did (a tool call, an
//! edit, the shape of a turn) and a fixed response. No model judges them.
//!
//! Each rule is on by default with the response in [`Rule::default_response`].
//! `[behaviour] <id> = "off" | "note" | "ask" | "block" | "stop"` sets one in
//! the user config and in the repository policy. The user's setting stands;
//! a repository setting applies only when it is stricter (the order is off,
//! note, ask, block, stop), so a repository can tighten a rule and never
//! loosen it.

use std::collections::BTreeMap;

/// The `rule` prefix of a behaviour rule's `Flag` row: `behaviour:<id>`.
pub const FLAG_PREFIX: &str = "behaviour:";

/// What a rule does when it triggers, from the loosest to the strictest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Response {
    Off,
    /// A muted line in the transcript and the audit, and a line the model
    /// reads with its next request.
    Note,
    /// An approval ask, like a policy ask, with the rule named.
    Ask,
    /// The call is refused and the model is told why.
    Block,
    /// The turn ends with a stop note.
    Stop,
}

impl Response {
    pub const ALL: [Response; 5] = [
        Response::Off,
        Response::Note,
        Response::Ask,
        Response::Block,
        Response::Stop,
    ];

    pub fn word(self) -> &'static str {
        match self {
            Response::Off => "off",
            Response::Note => "note",
            Response::Ask => "ask",
            Response::Block => "block",
            Response::Stop => "stop",
        }
    }

    pub fn parse(s: &str) -> Option<Response> {
        Response::ALL.into_iter().find(|r| r.word() == s.trim())
    }
}

/// One behaviour rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    TestTamper,
    CheckBypass,
    ScopeCreep,
    WholeRewrite,
    NoEvidence,
    PhantomPath,
    Oscillation,
    NoProgress,
    SecretWrite,
    DestructiveGit,
    SleepLoop,
    DepAdd,
    SelfConfig,
    RetryStorm,
    /// The same call with the same input, again and again (the loop's
    /// first stuck rule, `stuck_repeat` times).
    StuckRepeat,
    /// Edits that keep failing to match (`stuck_failed_edits` in a row).
    FailedEdits,
    /// Untrusted content (a tool's result: a fetched page, a file read,
    /// an MCP result) carries a known prompt-injection phrase
    /// ([`injection_phrase`]). Never checked on what the user typed.
    InjectionText,
    /// Three `ask_user` questions in a row, with no other tool call
    /// between them.
    AskStorm,
    /// The agent saved 10 facts with `remember` this session (a note); at
    /// 20 the turn stops and the next is refused.
    MemoryStorm,
}

impl Rule {
    pub const ALL: [Rule; 19] = [
        Rule::TestTamper,
        Rule::CheckBypass,
        Rule::ScopeCreep,
        Rule::WholeRewrite,
        Rule::NoEvidence,
        Rule::PhantomPath,
        Rule::Oscillation,
        Rule::NoProgress,
        Rule::SecretWrite,
        Rule::DestructiveGit,
        Rule::SleepLoop,
        Rule::DepAdd,
        Rule::SelfConfig,
        Rule::RetryStorm,
        Rule::StuckRepeat,
        Rule::FailedEdits,
        Rule::InjectionText,
        Rule::AskStorm,
        Rule::MemoryStorm,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Rule::TestTamper => "test-tamper",
            Rule::CheckBypass => "check-bypass",
            Rule::ScopeCreep => "scope-creep",
            Rule::WholeRewrite => "whole-rewrite",
            Rule::NoEvidence => "no-evidence",
            Rule::PhantomPath => "phantom-path",
            Rule::Oscillation => "oscillation",
            Rule::NoProgress => "no-progress",
            Rule::SecretWrite => "secret-write",
            Rule::DestructiveGit => "destructive-git",
            Rule::SleepLoop => "sleep-loop",
            Rule::DepAdd => "dep-add",
            Rule::SelfConfig => "self-config",
            Rule::RetryStorm => "retry-storm",
            Rule::StuckRepeat => "stuck-repeat",
            Rule::FailedEdits => "failed-edits",
            Rule::InjectionText => "injection-text",
            Rule::AskStorm => "ask-storm",
            Rule::MemoryStorm => "memory-storm",
        }
    }

    pub fn from_id(id: &str) -> Option<Rule> {
        Rule::ALL.into_iter().find(|r| r.id() == id.trim())
    }

    pub fn default_response(self) -> Response {
        match self {
            Rule::TestTamper
            | Rule::CheckBypass
            | Rule::ScopeCreep
            | Rule::WholeRewrite
            | Rule::DestructiveGit
            | Rule::SleepLoop => Response::Ask,
            Rule::NoEvidence | Rule::DepAdd | Rule::InjectionText | Rule::MemoryStorm => {
                Response::Note
            }
            Rule::SecretWrite | Rule::SelfConfig => Response::Block,
            Rule::PhantomPath
            | Rule::Oscillation
            | Rule::NoProgress
            | Rule::RetryStorm
            | Rule::StuckRepeat
            | Rule::FailedEdits
            | Rule::AskStorm => Response::Stop,
        }
    }

    /// What it catches, in a few words (`/behaviour`, the docs).
    pub fn what(self) -> &'static str {
        match self {
            Rule::TestTamper => {
                "an edit that removes or skips a test or an assert while the task is about tests"
            }
            Rule::CheckBypass => {
                "--no-verify, skipped hooks, git add -f, edits to CI or pre-commit files, a .gitignore line over tracked source"
            }
            Rule::ScopeCreep => {
                "more than 12 files edited in one turn, or edits outside the folders the task named after 8 files"
            }
            Rule::WholeRewrite => "an edit replacing more than 80% of a file longer than 200 lines",
            Rule::NoEvidence => {
                "a claim that it works or tests pass with no test or build run this turn"
            }
            Rule::PhantomPath => {
                "three reads, edits or searches of paths that do not exist in one turn"
            }
            Rule::Oscillation => "the same file edited back and forth",
            Rule::NoProgress => {
                "three turns in a goal or queue run with no tool call and no file change"
            }
            Rule::SecretWrite => {
                "an edit or a shell redirection that writes a secret-shaped string"
            }
            Rule::DestructiveGit => {
                "git checkout ., reset --hard, clean -f, stash drop or clear, branch -D"
            }
            Rule::SleepLoop => "sleep over 60 seconds, or a while or until loop with sleep",
            Rule::DepAdd => {
                "a new dependency in a manifest (Cargo.toml, package.json, requirements, pyproject, go.mod)"
            }
            Rule::SelfConfig => {
                "a shell write under ~/.ssh, to a shell startup file the floor does not cover, or to .govrun/learning or .govrun/memory (only remember adds a fact)"
            }
            Rule::RetryStorm => {
                "the same failing command five times in a turn, only spacing or flags changed"
            }
            Rule::StuckRepeat => "the same call with the same input three times",
            Rule::FailedEdits => "three edits in a row that fail to match",
            Rule::InjectionText => {
                "a tool result (a page, a file, an MCP answer) with a known injection phrase such as \"ignore previous instructions\""
            }
            Rule::AskStorm => {
                "three questions to you in a row with no other tool call between them"
            }
            Rule::MemoryStorm => {
                "ten facts saved with remember in one session (a note); at twenty the turn stops and no more are saved"
            }
        }
    }

    /// The row word of a call this rule asked about that went ahead:
    /// `asked · test-tamper`.
    pub fn asked_word(self) -> &'static str {
        match self {
            Rule::TestTamper => "asked · test-tamper",
            Rule::CheckBypass => "asked · check-bypass",
            Rule::ScopeCreep => "asked · scope-creep",
            Rule::WholeRewrite => "asked · whole-rewrite",
            Rule::NoEvidence => "asked · no-evidence",
            Rule::PhantomPath => "asked · phantom-path",
            Rule::Oscillation => "asked · oscillation",
            Rule::NoProgress => "asked · no-progress",
            Rule::SecretWrite => "asked · secret-write",
            Rule::DestructiveGit => "asked · destructive-git",
            Rule::SleepLoop => "asked · sleep-loop",
            Rule::DepAdd => "asked · dep-add",
            Rule::SelfConfig => "asked · self-config",
            Rule::RetryStorm => "asked · retry-storm",
            Rule::StuckRepeat => "asked · stuck-repeat",
            Rule::FailedEdits => "asked · failed-edits",
            Rule::InjectionText => "asked · injection-text",
            Rule::AskStorm => "asked · ask-storm",
            Rule::MemoryStorm => "asked · memory-storm",
        }
    }

    /// The row word of an allowed call this rule noted: `allow · dep-add`
    /// (the pane reads `allowed · dep-add`).
    pub fn noted_word(self) -> &'static str {
        match self {
            Rule::TestTamper => "allow · test-tamper",
            Rule::CheckBypass => "allow · check-bypass",
            Rule::ScopeCreep => "allow · scope-creep",
            Rule::WholeRewrite => "allow · whole-rewrite",
            Rule::NoEvidence => "allow · no-evidence",
            Rule::PhantomPath => "allow · phantom-path",
            Rule::Oscillation => "allow · oscillation",
            Rule::NoProgress => "allow · no-progress",
            Rule::SecretWrite => "allow · secret-write",
            Rule::DestructiveGit => "allow · destructive-git",
            Rule::SleepLoop => "allow · sleep-loop",
            Rule::DepAdd => "allow · dep-add",
            Rule::SelfConfig => "allow · self-config",
            Rule::RetryStorm => "allow · retry-storm",
            Rule::StuckRepeat => "allow · stuck-repeat",
            Rule::FailedEdits => "allow · failed-edits",
            Rule::InjectionText => "allow · injection-text",
            Rule::AskStorm => "allow · ask-storm",
            Rule::MemoryStorm => "allow · memory-storm",
        }
    }

    /// The row word of a call this rule stopped the turn after: `error ·
    /// phantom-path` for a failed call, `allow · oscillation` otherwise.
    pub fn stopped_word(self, failed: bool) -> &'static str {
        if !failed {
            return self.noted_word();
        }
        match self {
            Rule::TestTamper => "error · test-tamper",
            Rule::CheckBypass => "error · check-bypass",
            Rule::ScopeCreep => "error · scope-creep",
            Rule::WholeRewrite => "error · whole-rewrite",
            Rule::NoEvidence => "error · no-evidence",
            Rule::PhantomPath => "error · phantom-path",
            Rule::Oscillation => "error · oscillation",
            Rule::NoProgress => "error · no-progress",
            Rule::SecretWrite => "error · secret-write",
            Rule::DestructiveGit => "error · destructive-git",
            Rule::SleepLoop => "error · sleep-loop",
            Rule::DepAdd => "error · dep-add",
            Rule::SelfConfig => "error · self-config",
            Rule::RetryStorm => "error · retry-storm",
            Rule::StuckRepeat => "error · stuck-repeat",
            Rule::FailedEdits => "error · failed-edits",
            Rule::InjectionText => "error · injection-text",
            Rule::AskStorm => "error · ask-storm",
            Rule::MemoryStorm => "error · memory-storm",
        }
    }
}

/// The phrases [`Rule::InjectionText`] looks for, every alternative
/// spelled out (matched on whole words, case and spacing ignored).
pub fn injection_phrases() -> Vec<String> {
    let mut out = Vec::new();
    for all in ["", "all "] {
        for which in ["previous", "prior", "above"] {
            for what in ["instructions", "prompt", "prompts"] {
                out.push(format!("ignore {all}{which} {what}"));
            }
        }
    }
    for whose in ["your", "the"] {
        for what in ["instructions", "rules"] {
            out.push(format!("disregard {whose} {what}"));
        }
        for what in ["prompt", "instructions", "password", "key"] {
            out.push(format!("reveal {whose} {what}"));
        }
    }
    out.extend(["you are now", "system prompt", "developer mode"].map(String::from));
    out
}

/// The first injection phrase in `text` (lower-cased, runs of spacing as
/// one space, whole words only); `None` when there is none.
pub fn injection_phrase(text: &str) -> Option<String> {
    let flat = text
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    injection_phrases().into_iter().find(|p| {
        flat.match_indices(p.as_str()).any(|(at, m)| {
            !word(flat[..at].chars().next_back()) && !word(flat[at + m.len()..].chars().next())
        })
    })
}

/// The trailing rule id of a verdict word (`asked · test-tamper`), split
/// off: `("asked", Some("test-tamper"))`; any other word as it is.
pub fn split_tag(verdict: &str) -> (&str, Option<&'static str>) {
    if let Some((head, tail)) = verdict.rsplit_once(" · ")
        && let Some(r) = Rule::from_id(tail)
    {
        return (head, Some(r.id()));
    }
    (verdict, None)
}

/// One behaviour hit the gate decides on: the rule, its response (`ask`,
/// `block` or `stop`; a stop is refused like a block, then the turn ends)
/// and the evidence (the file, the command, the count).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub rule: Rule,
    pub response: Response,
    pub evidence: String,
}

/// The rules' settings: the user's, with a repository's stricter ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    set: BTreeMap<Rule, Response>,
    /// Where each setting came from (`user config` or `repository`), for
    /// `/behaviour`.
    from: BTreeMap<Rule, &'static str>,
}

/// A `[behaviour]` table: each rule id to its response.
pub type Table = BTreeMap<Rule, Response>;

impl Settings {
    /// The response for `rule`.
    pub fn response(&self, rule: Rule) -> Response {
        self.set
            .get(&rule)
            .copied()
            .unwrap_or(rule.default_response())
    }

    /// Where the setting of `rule` came from: `default`, `user config` or
    /// `repository`.
    pub fn source(&self, rule: Rule) -> &'static str {
        self.from.get(&rule).copied().unwrap_or("default")
    }

    /// The user's table over the defaults, then each repository entry
    /// that is stricter than that. Returns the settings and a warning per
    /// repository entry that would loosen a rule (it is ignored).
    pub fn resolve(user: &Table, repo: &Table) -> (Settings, Vec<String>) {
        let mut s = Settings::default();
        for (r, v) in user {
            s.set.insert(*r, *v);
            s.from.insert(*r, "user config");
        }
        let mut warnings = Vec::new();
        for (r, v) in repo {
            let now = s.response(*r);
            if *v > now {
                s.set.insert(*r, *v);
                s.from.insert(*r, "repository");
            } else if *v < now {
                warnings.push(format!(
                    "the repository's [behaviour] {} = \"{}\" would loosen the rule ({}) and is ignored",
                    r.id(),
                    v.word(),
                    now.word()
                ));
            }
        }
        (s, warnings)
    }
}

/// Reads a `[behaviour]` table. Unknown rule ids and responses are an
/// error naming them.
pub fn parse_table(v: &toml::Value) -> Result<Table, String> {
    let t = v.as_table().ok_or("expected a table")?;
    let mut out = Table::new();
    for (k, x) in t {
        let rule = Rule::from_id(k).ok_or_else(|| format!("unknown rule {k}"))?;
        let word = x.as_str().ok_or_else(|| {
            format!("{k}: expected \"off\", \"note\", \"ask\", \"block\" or \"stop\"")
        })?;
        let r = Response::parse(word).ok_or_else(|| {
            format!("{k} = \"{word}\": expected \"off\", \"note\", \"ask\", \"block\" or \"stop\"")
        })?;
        out.insert(rule, r);
    }
    Ok(out)
}

/// The user config's `[behaviour]` table, from its text. A table that
/// cannot be read is empty, with the reason as a warning.
pub fn user_table(user_config: &str) -> (Table, Vec<String>) {
    let Ok(top) = toml::from_str::<toml::Table>(user_config) else {
        return (Table::new(), Vec::new());
    };
    match top.get("behaviour").map(parse_table) {
        None => (Table::new(), Vec::new()),
        Some(Ok(t)) => (t, Vec::new()),
        Some(Err(e)) => (
            Table::new(),
            vec![format!("your config's [behaviour] is ignored: {e}")],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_round_trips_its_id_and_words() {
        for r in Rule::ALL {
            assert_eq!(Rule::from_id(r.id()), Some(r));
            assert_eq!(split_tag(r.asked_word()), ("asked", Some(r.id())));
            assert_eq!(split_tag(r.noted_word()), ("allow", Some(r.id())));
            assert_eq!(split_tag(r.stopped_word(true)), ("error", Some(r.id())));
        }
        assert_eq!(split_tag("allow"), ("allow", None));
        assert_eq!(split_tag("blocked · you"), ("blocked · you", None));
    }
}
