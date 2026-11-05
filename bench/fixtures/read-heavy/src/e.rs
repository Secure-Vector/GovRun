//! Module e: one piece of the retry budget.

/// How many attempts module e allows.
pub const LIMIT: u32 = 4;

pub fn describe() -> String {
    format!("e allows {LIMIT} attempts")
}
