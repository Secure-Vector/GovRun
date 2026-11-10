//! What a transcription becomes in the input.

/// The fewest words a tap-mode recording (or `[voice] auto_submit`)
/// needs before it is sent on its own; fewer go into the input.
pub const SUBMIT_WORDS: usize = 3;

/// The transcription as typed text: whitespace folded, the engine's
/// non-speech markers (`[BLANK_AUDIO]`, `(silence)`, `[Music]`, `*cough*`)
/// dropped. `None` when no words are left: nothing was said.
pub fn clean(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut star = false;
    for c in raw.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            '*' => star = !star,
            _ if depth > 0 || star => {}
            c => out.push(c),
        }
    }
    let words: Vec<&str> = out.split_whitespace().collect();
    let text = words.join(" ");
    text.chars().any(char::is_alphanumeric).then_some(text)
}

/// `input` with `said` added at its end, a space between when `input`
/// does not already end in whitespace.
pub fn append(input: &str, said: &str) -> String {
    let mut out = input.to_string();
    if !out.is_empty() && !out.ends_with(char::is_whitespace) {
        out.push(' ');
    }
    out.push_str(said);
    out
}

/// Words in `text`.
pub fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_and_blank_results_are_dropped() {
        assert_eq!(clean("[BLANK_AUDIO]"), None);
        assert_eq!(clean("  (silence) "), None);
        assert_eq!(clean(" [ Silence ] "), None);
        assert_eq!(clean("*cough* ."), None);
        assert_eq!(clean(""), None);
        assert_eq!(
            clean(" Run the tests  [Music] again. "),
            Some("Run the tests again.".to_string())
        );
        assert_eq!(clean("\n Hello world.\n"), Some("Hello world.".into()));
    }

    #[test]
    fn text_is_added_at_the_end_with_one_space() {
        assert_eq!(append("", "hi"), "hi");
        assert_eq!(append("fix", "the bug"), "fix the bug");
        assert_eq!(append("fix ", "the bug"), "fix the bug");
        assert_eq!(append("a\n", "b"), "a\nb");
        assert_eq!(words("one two  three"), 3);
    }
}
