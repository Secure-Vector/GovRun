//! Module c: one piece of the retry budget.

/// How many attempts module c allows.
pub const LIMIT: u32 = 2;

pub fn describe() -> String {
    format!("c allows {LIMIT} attempts")
}
