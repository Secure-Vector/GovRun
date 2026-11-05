//! Corrective notes the loop gives the model. They move to `policy.toml`
//! later; here they are constants.

/// After the same call (tool and input) was made `stuck_repeat` times.
pub fn repeated_call(n: u8) -> String {
    format!(
        "The same call has been made {n} times with the same result. \
         Change approach or explain what is missing."
    )
}

/// After `stuck_failed_edits` consecutive edits failed.
pub fn failed_edits(n: u8) -> String {
    let count = match n {
        1 => "One edit".to_string(),
        2 => "Two edits".to_string(),
        3 => "Three edits".to_string(),
        n => format!("{n} edits"),
    };
    format!("{count} failed to match. Read the exact current lines before editing.")
}

/// The tool result for a call the loop did not run because the turn stopped.
pub fn not_run(stop: &str) -> String {
    format!("not run: the turn stopped ({stop})")
}

/// The tool result for a call the gate could not be asked about.
pub const GATE_UNAVAILABLE: &str = "blocked by default: the gate could not be reached";

/// The session's one dim line the first time a fetch reaches a new site
/// without asking (`[web] fetch = "allow"`).
pub const FETCH_OPEN_HINT: &str = "fetch is allowed · /permissions fetch ask makes it ask first";

/// Consecutive responses whose calls were all refused before the turn stops.
pub const REFUSED_ALL_LIMIT: u32 = 3;
