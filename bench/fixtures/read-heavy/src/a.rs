//! Module a: one piece of the retry budget.

/// How many attempts module a allows.
pub const LIMIT: u32 = 3;

pub fn describe() -> String {
    format!("a allows {LIMIT} attempts")
}
