//! A shell command that only prints text the model wrote.
//!
//! The model sometimes answers through `cat <<'EOF' … EOF`, which leaves
//! its words in a tool result the quiet transcript never draws. This
//! recognises that one shape, deterministically, and returns what the
//! command prints so the pane can show it. Anything with a redirect, a
//! pipe, a second command or an expansion is not this shape.

/// What `command` prints, when it is a bare heredoc to stdout (`cat <<'X'`
/// or `cat <<-'X'`, a quoted delimiter) or a lone `echo`/`printf` of one
/// quoted block. `None` for anything else.
pub fn stdout_text(command: &str) -> Option<String> {
    let command = command.trim_matches(['\n', '\r', ' ', '\t']);
    heredoc(command).or_else(|| quoted_print(command))
}

fn heredoc(c: &str) -> Option<String> {
    let (first, rest) = c.split_once('\n')?;
    let toks: Vec<&str> = first.split_whitespace().collect();
    let op = match toks.as_slice() {
        ["cat", op] => (*op).to_string(),
        ["cat", op, delim] => format!("{op}{delim}"),
        _ => return None,
    };
    let (strip, delim) = match op.strip_prefix("<<-") {
        Some(d) => (true, d),
        None => (false, op.strip_prefix("<<")?),
    };
    // A quoted delimiter means no expansion: the body prints as written.
    let word = if delim.len() >= 3
        && ((delim.starts_with('\'') && delim.ends_with('\''))
            || (delim.starts_with('"') && delim.ends_with('"')))
    {
        &delim[1..delim.len() - 1]
    } else {
        return None;
    };
    if word.is_empty() || word.contains(['\'', '"', '\\', '$', '`', ' ', '<', '>', '|', ';', '&']) {
        return None;
    }
    let mut body: Vec<&str> = Vec::new();
    let mut closed = false;
    let mut tail = String::new();
    for l in rest.split('\n') {
        if closed {
            tail.push_str(l);
            continue;
        }
        let probe = if strip { l.trim_start_matches('\t') } else { l };
        if probe == word {
            closed = true;
        } else {
            body.push(if strip { probe } else { l });
        }
    }
    (closed && tail.trim().is_empty()).then(|| body.join("\n"))
}

fn quoted_print(c: &str) -> Option<String> {
    let (cmd, arg) = c.split_once(char::is_whitespace)?;
    let arg = arg.trim();
    let text = if arg.len() >= 2 && arg.starts_with('\'') && arg.ends_with('\'') {
        &arg[1..arg.len() - 1]
    } else if arg.len() >= 2 && arg.starts_with('"') && arg.ends_with('"') {
        let t = &arg[1..arg.len() - 1];
        if t.contains(['$', '`', '\\']) {
            return None;
        }
        t
    } else {
        return None;
    };
    if text.contains(if arg.starts_with('\'') { '\'' } else { '"' }) {
        return None;
    }
    match cmd {
        "echo" => Some(text.to_string()),
        "printf" if !text.contains(['%', '\\']) => Some(text.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::stdout_text;

    #[test]
    fn a_quoted_heredoc_to_stdout_is_what_it_prints() {
        let c = "cat << 'EOF'\n## Plan\n- one\nEOF";
        assert_eq!(stdout_text(c).as_deref(), Some("## Plan\n- one"));
        assert_eq!(
            stdout_text("cat <<-\"END\"\n\tx\n\tEND\n").as_deref(),
            Some("x")
        );
    }

    #[test]
    fn anything_that_does_more_than_print_is_not_shown() {
        for c in [
            "cat <<'EOF' > out.md\nx\nEOF",
            "cat <<'EOF' | tee out\nx\nEOF",
            "cat <<EOF\n$HOME\nEOF",
            "cat <<'EOF'\nx\nEOF\nrm -rf build",
            "cat <<'EOF'\nunterminated",
            "echo 'a' > f",
            "echo \"$HOME\"",
            "ls -la",
            "printf '%s' x",
        ] {
            assert_eq!(stdout_text(c), None, "{c}");
        }
    }

    #[test]
    fn a_lone_echo_or_printf_of_one_quoted_block_is_shown() {
        assert_eq!(stdout_text("echo 'a\nb'").as_deref(), Some("a\nb"));
        assert_eq!(stdout_text("printf \"x y\"").as_deref(), Some("x y"));
    }
}
