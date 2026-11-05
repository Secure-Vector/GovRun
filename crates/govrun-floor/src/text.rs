//! One-line, secret-free reason text.

/// The longest reason kept, in characters.
pub const REASON_MAX: usize = 160;

/// `text` as one line: secrets redacted, control characters and runs of
/// white space folded to one space, cut to [`REASON_MAX`] characters.
pub fn sanitize(text: &str) -> String {
    let (redacted, _) = govrun_core::secrets::redact(text);
    let mut out = String::with_capacity(redacted.len());
    let mut space = false;
    for c in redacted.chars() {
        if c.is_whitespace() || c.is_control() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    if out.chars().count() > REASON_MAX {
        let mut cut: String = out.chars().take(REASON_MAX - 1).collect();
        cut.push('…');
        return cut;
    }
    out
}
