//! Module f: one piece of the retry budget.

/// How many attempts module f allows.
pub const LIMIT: u32 = 6;

pub fn describe() -> String {
    format!("f allows {LIMIT} attempts")
}
