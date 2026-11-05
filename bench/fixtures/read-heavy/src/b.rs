//! Module b: one piece of the retry budget.

/// How many attempts module b allows.
pub const LIMIT: u32 = 7;

pub fn describe() -> String {
    format!("b allows {LIMIT} attempts")
}
