//! `decide_before_model_call`: write a note under pressure, compact at the
//! soft cap.

use govrun_core::tokens_text;

use crate::types::{Decision, LedgerStats, Mode, Reason, SessionStats, Strategy, StrategyPolicy};

/// Percent of the window in use, rounded down; 0 for an empty window.
pub fn used_pct(l: &LedgerStats) -> u64 {
    if l.window == 0 {
        return 0;
    }
    (u128::from(l.used) * 100 / u128::from(l.window)) as u64
}

fn soft_cap_tokens(l: &LedgerStats) -> u64 {
    (u128::from(l.window) * u128::from(l.soft_cap_pct.min(100)) / 100) as u64
}

/// Checked before each model call. At the soft cap: one `Compact`. Otherwise,
/// the first time the ledger passes `note_on_pressure_pct` in a compaction
/// cycle, and only when no note was written this turn: one `Advise` asking
/// the model to note its decisions. The agent records the note by setting
/// `SessionStats::pressure_noted_at` to `LedgerStats::compactions`.
pub fn decide_before_model_call(
    l: &LedgerStats,
    session: &SessionStats,
    p: &StrategyPolicy,
) -> Vec<Decision> {
    if p.mode == Mode::Off || l.window == 0 {
        return Vec::new();
    }
    let pct = used_pct(l);
    let cap = soft_cap_tokens(l);
    if l.soft_cap_pct > 0 && l.used >= cap && p.allows(Strategy::Compress) {
        let target = cap.saturating_sub(l.reserve);
        let saved = l.used.saturating_sub(target);
        return vec![Decision::Compact {
            target,
            why: Reason {
                strategy: Strategy::Compress,
                line: format!(
                    "compress · context at {pct}% · compact ({} → {})",
                    tokens_text(l.used),
                    tokens_text(target)
                ),
                saved_estimate: saved,
                hint: None,
            },
        }];
    }
    let pressured = pct >= u64::from(p.note_on_pressure_pct);
    let already = session.pressure_noted_at == Some(l.compactions);
    let noted_this_turn = session.notes > session.notes_at_turn_start;
    if pressured && !already && !noted_this_turn && p.allows(Strategy::Write) {
        let note =
            "write a note of the decisions so far; older tool results may be compacted".to_string();
        return vec![Decision::Advise {
            note,
            why: Reason {
                strategy: Strategy::Write,
                line: format!("write · context at {pct}% · note your decisions (0 → 1 note)"),
                saved_estimate: 0,
                hint: None,
            },
        }];
    }
    Vec::new()
}
