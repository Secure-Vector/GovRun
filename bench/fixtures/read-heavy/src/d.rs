//! Module d: one piece of the retry budget.

/// How many attempts module d allows.
pub const LIMIT: u32 = 5;

pub fn describe() -> String {
    format!("d allows {LIMIT} attempts")
}
