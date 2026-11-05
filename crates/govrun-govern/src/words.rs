//! Shell words for the safety floor: the gate hands the floor the same
//! words the floor would split itself, from `govrun_floor::shell_words`.

/// The words of `command`, split by the floor's tokenizer.
pub fn shell_words(command: &str) -> Vec<String> {
    govrun_floor::shell_words(command)
}
