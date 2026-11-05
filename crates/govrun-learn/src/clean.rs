//! Text taken from session logs is untrusted: a path, a command or a
//! sensor message can carry newlines, escape bytes or a secret. Nothing
//! from a log reaches a proposal unless it passes [`safe_text`], and
//! nothing reaches the terminal without going through [`display`].

use govrun_tools::secrets::redact;

use crate::report::{Finding, Proposal};

/// The longest proposal text `/learn` writes.
const MAX_PROPOSAL_CHARS: usize = 400;

/// `text` when it is safe to write as one brief line or journal fact:
/// no secret, no control character (newlines, carriage returns, escape
/// bytes), no leading `#` (a heading), no backtick fence, not empty and
/// not too long. `None` otherwise; the caller drops the proposal rather
/// than writing a changed text.
pub fn safe_text(text: &str) -> Option<&str> {
    let t = text.trim();
    let (_, hits) = redact(text);
    let ok = hits == 0
        && t == text
        && !t.is_empty()
        && t.chars().count() <= MAX_PROPOSAL_CHARS
        && !t.chars().any(char::is_control)
        && !t.starts_with('#')
        && !t.starts_with('`')
        && !t.contains("```");
    ok.then_some(t)
}

/// A glob the brief's `## Never touch` accepts.
pub fn safe_glob(glob: &str) -> bool {
    safe_text(glob).is_some() && !glob.contains('`') && globset::Glob::new(glob).is_ok()
}

/// Programs a learned brief command may start with. Anything else seen in
/// a log (a script, an interpreter running a file) is never proposed.
const ALLOWED_PROGRAMS: [&str; 16] = [
    "cargo", "npm", "pnpm", "yarn", "npx", "pytest", "go", "ruff", "mypy", "tsc", "eslint",
    "prettier", "black", "jest", "vitest", "make",
];

/// Whether `cmd` starts with an allowlisted program (`python -m pytest`
/// and `python3 -m pytest` included).
pub fn allowed_program(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    match words.as_slice() {
        [first, ..] if ALLOWED_PROGRAMS.contains(first) => true,
        [py, "-m", "pytest", ..] => matches!(*py, "python" | "python3"),
        _ => false,
    }
}

/// A `name` for `## Options`, `[limits]` or `[model]`.
fn safe_key(k: &str) -> bool {
    !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

/// Whether every text a proposal would write is safe.
pub fn safe_proposal(p: &Proposal) -> bool {
    match p {
        Proposal::BriefRule(t) | Proposal::MemoryAdd(t) => safe_text(t).is_some(),
        Proposal::BriefCommand { name, cmd } => {
            safe_key(name) && safe_text(cmd).is_some() && allowed_program(cmd)
        }
        Proposal::NeverTouch(g) => safe_glob(g),
        Proposal::Limit { key, value } => {
            safe_key(key) && !value.is_empty() && value.chars().all(|c| c.is_ascii_digit())
        }
        Proposal::MemoryPrune(id) => !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()),
        Proposal::Unpin(r) | Proposal::DefaultModel(r) => {
            safe_text(r).is_some() && !r.contains(' ')
        }
    }
}

/// `text` fit for the terminal and the transcript: secrets redacted,
/// every control character a space.
pub fn display(text: &str) -> String {
    let (red, _) = redact(text);
    red.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Drops findings with an unsafe proposal; cleans the rest for display.
pub fn clean_findings(findings: Vec<Finding>) -> Vec<Finding> {
    findings
        .into_iter()
        .filter(|f| safe_proposal(&f.proposal))
        .map(|mut f| {
            f.title = display(&f.title);
            f.evidence = f.evidence.iter().map(|e| display(e)).collect();
            f
        })
        .collect()
}
