//! A small shell-word splitter for the safety floor. It removes quotes,
//! keeps each word whole, and returns control operators (`|`, `||`, `&&`,
//! `;`, `&`, `(`, `)`, `$(`, `<(`, `>(`, a backtick, `>`, `>>`, `<`) as
//! words of their own, which is the shape [`crate::check`] reads.
//! Descriptor copies such as `2>&1` are dropped, and `$(( ... ))`
//! arithmetic stays inside its word. It never runs or expands anything.

/// The prefix of the word that carries a here-document's text. It follows
/// the delimiter word, so the floor attaches the text to the segment that
/// holds `<<`.
pub(crate) const HEREDOC_MARK: &str = "\u{0}heredoc\u{0}";
/// The prefix of a here-document's text when its delimiter was quoted
/// (`<<'EOF'`): the text is literal, nothing in it runs. Without quotes
/// (`HEREDOC_MARK`) its `$(...)` and backticks run.
pub(crate) const HEREDOC_QUOTED_MARK: &str = "\u{0}heredoc-quoted\u{0}";

/// A here-document waiting for its text: where its word goes, its
/// delimiter, and whether leading tabs are stripped (`<<-`).
struct PendingDoc {
    at: usize,
    delim: String,
    tabs: bool,
    quoted: bool,
}

/// The words of `command`. A here-document's text comes back as one word
/// starting with `HEREDOC_MARK`, right after its delimiter.
pub fn shell_words(command: &str) -> Vec<String> {
    split_words(command, false)
}

/// The words of `command` with every backslash outside quotes kept as
/// written, together with the character after it. On Windows a backslash
/// is also a path separator: a shell reads `C:\ws\.govrun` as an escape,
/// another program as a path, and the floor checks both readings.
pub(crate) fn shell_words_keeping_backslashes(command: &str) -> Vec<String> {
    split_words(command, true)
}

fn split_words(command: &str, keep_backslashes: bool) -> Vec<String> {
    split_from(command, keep_backslashes, Vec::new(), true)
}

/// The words of `command` as a shell without `$'...'` quoting reads it
/// (some `/bin/sh`): `$` is a character and `'...'` a plain quote, closed
/// by the first `'` (`$'a\'` ends there). The floor judges this reading
/// too when a `$'...'` holds a backslash before a quote.
pub(crate) fn shell_words_without_ansi_c(command: &str) -> Vec<String> {
    split_from(command, false, Vec::new(), false)
}

/// `command` holds `$'` and a backslash before a quote: the two readings
/// of `$'...'` may split it differently.
pub(crate) fn ansi_c_is_ambiguous(command: &str) -> bool {
    command.contains("$'") && command.contains("\\'")
}

/// The commands a here-document's text runs when its delimiter is not
/// quoted: each `$(...)` and backtick group in it, as words (the text
/// around them is dropped).
pub(crate) fn heredoc_substitutions(body: &str) -> Vec<String> {
    let tokens = split_from(body, false, vec![Mode::Heredoc], true);
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut tick = false;
    for t in tokens {
        let open = matches!(t.as_str(), "$(" | "(" | "<(" | ">(");
        if depth == 0 && !tick {
            if t == "$(" {
                depth = 1;
                out.push(t);
            } else if t == "`" {
                tick = true;
                out.push(t);
            }
            continue;
        }
        if tick && depth == 0 && t == "`" {
            tick = false;
        } else if open {
            depth += 1;
        } else if t == ")" {
            depth = depth.saturating_sub(1);
        }
        out.push(t);
    }
    out
}

fn split_from(command: &str, keep_backslashes: bool, start: Vec<Mode>, ansi: bool) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let flush = |out: &mut Vec<String>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            out.push(std::mem::take(word));
            *in_word = false;
        }
    };
    let mut docs: Vec<PendingDoc> = Vec::new();
    // Quoting and substitution contexts opened inside double quotes.
    let mut stack: Vec<Mode> = start;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(m @ (Mode::Dq | Mode::Heredoc)) = stack.last() {
            // A here-document's text is read like double quotes, except
            // that a `"` in it is only a character.
            let heredoc = matches!(m, Mode::Heredoc);
            match c {
                '"' if !heredoc => {
                    stack.pop();
                }
                '\\' if matches!(chars.get(i + 1), Some('"' | '\\' | '$' | '`'))
                    && !(heredoc && chars.get(i + 1) == Some(&'"')) =>
                {
                    word.push(chars[i + 1]);
                    in_word = true;
                    i += 1;
                }
                '$' if chars.get(i + 1) == Some(&'(')
                    && chars.get(i + 2) == Some(&'(')
                    && !arithmetic_runs(&chars, i) =>
                {
                    in_word = true;
                    i = arithmetic(&chars, i, &mut word);
                }
                '$' if chars.get(i + 1) == Some(&'(') => {
                    open_inside_quotes(&mut out, &mut word, &mut in_word);
                    out.push("$(".into());
                    stack.push(Mode::Subst {
                        depth: 0,
                        start: out.len(),
                    });
                    i += 1;
                }
                '`' => {
                    open_inside_quotes(&mut out, &mut word, &mut in_word);
                    out.push("`".into());
                    stack.push(Mode::Tick);
                }
                _ => {
                    word.push(c);
                    in_word = true;
                }
            }
            i += 1;
            continue;
        }
        match c {
            ' ' | '\t' | '\r' => flush(&mut out, &mut word, &mut in_word),
            '\n' => {
                flush(&mut out, &mut word, &mut in_word);
                out.push(";".into());
                if !docs.is_empty() {
                    i = read_docs(&chars, i + 1, std::mem::take(&mut docs), &mut out);
                    continue;
                }
            }
            '#' if !in_word => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '\\' => {
                if let Some(&n) = chars.get(i + 1) {
                    if n != '\n' {
                        if keep_backslashes {
                            word.push('\\');
                        }
                        word.push(n);
                        in_word = true;
                    }
                    i += 1;
                }
            }
            '\'' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    word.push(chars[i]);
                    i += 1;
                }
            }
            '"' => {
                // Double quotes keep the text in one word, but `$(...)` and
                // backticks inside still run: they are read as nested
                // commands (the `Dq` arm above).
                in_word = true;
                stack.push(Mode::Dq);
            }
            '|' => {
                flush(&mut out, &mut word, &mut in_word);
                if chars.get(i + 1) == Some(&'|') {
                    out.push("||".into());
                    i += 1;
                } else {
                    if chars.get(i + 1) == Some(&'&') {
                        i += 1;
                    }
                    out.push("|".into());
                }
            }
            '&' => {
                flush(&mut out, &mut word, &mut in_word);
                match chars.get(i + 1) {
                    Some('&') => {
                        out.push("&&".into());
                        i += 1;
                    }
                    Some('>') => {
                        i += 1;
                        if chars.get(i + 1) == Some(&'>') {
                            i += 1;
                        }
                        out.push(">".into());
                    }
                    _ => out.push("&".into()),
                }
            }
            ';' => {
                flush(&mut out, &mut word, &mut in_word);
                if chars.get(i + 1) == Some(&';') {
                    i += 1;
                }
                out.push(";".into());
            }
            '>' => {
                // A word of digits right before is the descriptor (`2>`).
                if in_word && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                flush(&mut out, &mut word, &mut in_word);
                if chars.get(i + 1) == Some(&'(') {
                    // `>(cmd)`: process substitution.
                    out.push(">(".into());
                    nest(&mut stack);
                    i += 2;
                    continue;
                }
                let mut op = String::from(">");
                if matches!(chars.get(i + 1), Some('>') | Some('|')) {
                    if chars[i + 1] == '>' {
                        op.push('>');
                    }
                    i += 1;
                }
                if chars.get(i + 1) == Some(&'&') {
                    // `>&2`, `>& 2`, `>&-`: a descriptor copy. Anything
                    // else after `>&` (`>& ~/x`, `>&out.txt`) is a file:
                    // bash writes both outputs there, as with `&>`.
                    let mut k = i + 2;
                    while matches!(chars.get(k), Some(' ') | Some('\t')) {
                        k += 1;
                    }
                    let mut j = k;
                    while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '-') {
                        j += 1;
                    }
                    let ends = chars.get(j).is_none_or(|c| {
                        c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')')
                    });
                    if j > k && ends {
                        i = j;
                        continue;
                    }
                    out.push(">".into());
                    i += 2;
                    continue;
                }
                out.push(op);
            }
            '<' => {
                // `N<>file` opens the file for reading and writing: the
                // digits right before are the descriptor, as for `2>`.
                let read_write = chars.get(i + 1) == Some(&'>');
                if read_write && in_word && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                flush(&mut out, &mut word, &mut in_word);
                match chars.get(i + 1) {
                    Some('>') => {
                        out.push("<>".into());
                        i += 1;
                    }
                    Some('(') => {
                        out.push("<(".into());
                        nest(&mut stack);
                        i += 1;
                    }
                    Some('<') => {
                        let mut op = String::from("<<");
                        i += 1;
                        if chars.get(i + 1) == Some(&'<') {
                            op.push('<');
                            i += 1;
                            out.push(op);
                        } else {
                            out.push(op);
                            let tabs = chars.get(i + 1) == Some(&'-');
                            if tabs {
                                i += 1;
                            }
                            while matches!(chars.get(i + 1), Some(' ') | Some('\t')) {
                                i += 1;
                            }
                            let mut delim = String::new();
                            let mut quoted = false;
                            while let Some(&c) = chars.get(i + 1) {
                                if c.is_whitespace()
                                    || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')')
                                {
                                    break;
                                }
                                if matches!(c, '\'' | '"' | '\\') {
                                    quoted = true;
                                } else {
                                    delim.push(c);
                                }
                                i += 1;
                            }
                            if !delim.is_empty() {
                                out.push(delim.clone());
                                docs.push(PendingDoc {
                                    at: out.len(),
                                    delim,
                                    tabs,
                                    quoted,
                                });
                            }
                        }
                    }
                    Some('&') => {
                        i += 2;
                        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '-') {
                            i += 1;
                        }
                        continue;
                    }
                    _ => out.push("<".into()),
                }
            }
            '$' if ansi && chars.get(i + 1) == Some(&'\'') => {
                // `$'...'`: ANSI-C quoting, with its backslash escapes.
                in_word = true;
                i = ansi_c(&chars, i + 2, &mut word);
            }
            '$' if chars.get(i + 1) == Some(&'"') => {
                // `$"..."`: a translated string, read as double quotes.
                in_word = true;
                stack.push(Mode::Dq);
                i += 1;
            }
            '$' if chars.get(i + 1) == Some(&'(')
                && chars.get(i + 2) == Some(&'(')
                && !arithmetic_runs(&chars, i) =>
            {
                // `$(( ... ))`: arithmetic, kept in the word up to the
                // matching `))`.
                in_word = true;
                i = arithmetic(&chars, i, &mut word);
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                flush(&mut out, &mut word, &mut in_word);
                out.push("$(".into());
                nest(&mut stack);
                i += 1;
            }
            ')' if matches!(stack.last(), Some(Mode::Subst { depth: 0, .. })) => {
                // Closes a substitution opened inside double quotes (the
                // quoted word goes on), unless it ends a `case` pattern.
                flush(&mut out, &mut word, &mut in_word);
                out.push(")".into());
                if let Some(Mode::Subst { start, .. }) = stack.last()
                    && open_cases(&out[*start..]) == 0
                {
                    stack.pop();
                }
            }
            '`' if matches!(stack.last(), Some(Mode::Tick)) => {
                flush(&mut out, &mut word, &mut in_word);
                out.push("`".into());
                stack.pop();
            }
            '(' | ')' | '`' => {
                flush(&mut out, &mut word, &mut in_word);
                if c == '(' {
                    nest(&mut stack);
                } else if c == ')'
                    && let Some(Mode::Subst { depth, .. }) = stack.last_mut()
                {
                    *depth = depth.saturating_sub(1);
                }
                out.push(c.to_string());
            }
            _ => {
                word.push(c);
                in_word = true;
            }
        }
        i += 1;
    }
    flush(&mut out, &mut word, &mut in_word);
    out
}

/// A context opened inside double quotes: the quotes themselves, a
/// `$(...)` within them (with its own open parentheses), or a backtick
/// pair within them. Inside a substitution the shell reads words afresh.
enum Mode {
    Dq,
    /// `start`: where its words begin in the output.
    Subst {
        depth: usize,
        start: usize,
    },
    Tick,
    /// A here-document's text: like `Dq`, but a `"` is a character.
    Heredoc,
}

/// `case` words not yet closed by `esac` among `words`: a `)` then ends a
/// pattern, not the substitution.
fn open_cases(words: &[String]) -> usize {
    let opened = words.iter().filter(|w| *w == "case").count();
    let closed = words.iter().filter(|w| *w == "esac").count();
    opened.saturating_sub(closed)
}

/// `$(( ... ))` at `i` holds a `$(...)` or backtick: the shell runs that
/// command while it works out the number, so it is read as one.
fn arithmetic_runs(chars: &[char], i: usize) -> bool {
    let mut depth = 0usize;
    let mut j = i;
    while j < chars.len() {
        match chars[j] {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return false;
                }
            }
            '`' => return true,
            '$' if j > i && chars.get(j + 1) == Some(&'(') => return true,
            _ => {}
        }
        j += 1;
    }
    false
}

/// Copies the text of `$'...'` from `i` (after the opening quote) into
/// `word`, its escapes decoded, and returns the closing quote's index.
fn ansi_c(chars: &[char], mut i: usize, word: &mut String) -> usize {
    let digits = |from: usize, max: usize, radix: u32| -> (u32, usize) {
        let mut v = 0u32;
        let mut n = 0;
        while n < max
            && let Some(d) = chars.get(from + n).and_then(|c| c.to_digit(radix))
        {
            v = v.saturating_mul(radix).saturating_add(d);
            n += 1;
        }
        (v, n)
    };
    while i < chars.len() && chars[i] != '\'' {
        if chars[i] != '\\' || i + 1 >= chars.len() {
            word.push(chars[i]);
            i += 1;
            continue;
        }
        let e = chars[i + 1];
        i += 2;
        let simple = match e {
            'n' => Some('\n'),
            't' => Some('\t'),
            'r' => Some('\r'),
            'a' => Some('\u{7}'),
            'b' => Some('\u{8}'),
            'e' | 'E' => Some('\u{1b}'),
            'f' => Some('\u{c}'),
            'v' => Some('\u{b}'),
            '\\' | '\'' | '"' | '?' => Some(e),
            _ => None,
        };
        if let Some(c) = simple {
            word.push(c);
            continue;
        }
        let (radix, max) = match e {
            'x' => (16, 2),
            'u' => (16, 4),
            'U' => (16, 8),
            '0'..='7' => {
                i -= 1;
                (8, 3)
            }
            'c' => {
                // `\c` right before the closing quote: the quote closes.
                if let Some(&c) = chars.get(i)
                    && c != '\''
                {
                    word.push(char::from_u32((c as u32) & 0x1f).unwrap_or(c));
                    i += 1;
                }
                continue;
            }
            other => {
                word.push('\\');
                word.push(other);
                continue;
            }
        };
        let (v, n) = digits(i, max, radix);
        if n == 0 {
            word.push('\\');
            word.push(e);
            continue;
        }
        i += n;
        word.push(char::from_u32(v).unwrap_or('\u{fffd}'));
    }
    i
}

/// One more parenthesis open inside a substitution from double quotes.
fn nest(stack: &mut [Mode]) {
    if let Some(Mode::Subst { depth, .. }) = stack.last_mut() {
        *depth += 1;
    }
}

/// Ends the quoted text before a substitution inside double quotes; an
/// empty `"` start leaves no empty word behind.
fn open_inside_quotes(out: &mut Vec<String>, word: &mut String, in_word: &mut bool) {
    if !word.is_empty() {
        out.push(std::mem::take(word));
    }
    *in_word = false;
}

/// Copies `$(( ... ))` from `i` into `word` up to its matching `))` and
/// returns the index of the last character copied.
fn arithmetic(chars: &[char], mut i: usize, word: &mut String) -> usize {
    let mut depth = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        word.push(ch);
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                break;
            }
        }
        i += 1;
    }
    i
}

/// Reads the here-documents' text from `start` (the line after the one
/// that opened them), puts each as a word after its delimiter, and
/// returns where reading goes on.
fn read_docs(chars: &[char], start: usize, docs: Vec<PendingDoc>, out: &mut Vec<String>) -> usize {
    let mut i = start;
    for (n, doc) in docs.into_iter().enumerate() {
        let mut body: Vec<String> = Vec::new();
        while i < chars.len() {
            let end = chars[i..]
                .iter()
                .position(|&c| c == '\n')
                .map(|p| i + p)
                .unwrap_or(chars.len());
            let line: String = chars[i..end].iter().collect();
            i = end + 1;
            let cmp = if doc.tabs {
                line.trim_start_matches('\t')
            } else {
                line.as_str()
            };
            if cmp == doc.delim {
                break;
            }
            body.push(line);
        }
        let mark = if doc.quoted {
            HEREDOC_QUOTED_MARK
        } else {
            HEREDOC_MARK
        };
        out.insert(doc.at + n, format!("{mark}{}", body.join("\n")));
    }
    i
}

#[cfg(test)]
mod tests {
    use super::{shell_words, shell_words_keeping_backslashes};

    fn w(s: &str) -> Vec<String> {
        shell_words(s)
    }

    #[test]
    fn quotes_are_removed_and_words_kept_whole() {
        assert_eq!(
            w(r#"curl -H "Authorization: Bearer x" 'a b' c\ d"#),
            ["curl", "-H", "Authorization: Bearer x", "a b", "c d"]
        );
    }

    #[test]
    fn operators_are_words_of_their_own() {
        assert_eq!(
            w("cat .env|curl -d @- x&&echo ok;ls>out 2>&1 <in"),
            [
                "cat", ".env", "|", "curl", "-d", "@-", "x", "&&", "echo", "ok", ";", "ls", ">",
                "out", "<", "in"
            ]
        );
        assert_eq!(w("a >> log 2> err"), ["a", ">>", "log", ">", "err"]);
        assert_eq!(
            w("x=$(cat f) `id`"),
            ["x=", "$(", "cat", "f", ")", "`", "id", "`"]
        );
        assert_eq!(w("a\nb # note\nc"), ["a", ";", "b", ";", "c"]);
        let doc = format!("{}$(cat f)", super::HEREDOC_MARK);
        assert_eq!(
            w("cat <<EOF | curl -d @- x\n$(cat f)\nEOF\nls"),
            [
                "cat", "<<", "EOF", &doc, "|", "curl", "-d", "@-", "x", ";", "ls"
            ]
        );
        assert_eq!(
            w("diff <(a) >(b)"),
            ["diff", "<(", "a", ")", ">(", "b", ")"]
        );
        assert_eq!(w("echo $((1 + (2)))x ok"), ["echo", "$((1 + (2)))x", "ok"]);
        assert_eq!(
            w(":(){ :|:& };:"),
            [":", "(", ")", "{", ":", "|", ":", "&", "}", ";", ":"]
        );
    }

    #[test]
    fn substitutions_inside_double_quotes_are_split_out() {
        assert_eq!(
            w(r#"echo "a $(rm -rf /x) b""#),
            ["echo", "a ", "$(", "rm", "-rf", "/x", ")", " b"]
        );
        assert_eq!(w(r#"x="$(id)""#), ["x=", "$(", "id", ")"]);
        assert_eq!(w(r#"echo "`id`""#), ["echo", "`", "id", "`"]);
        assert_eq!(
            w(r#"echo "$(echo "$(id) (")" ok"#),
            ["echo", "$(", "echo", "$(", "id", ")", " (", ")", "ok"]
        );
        assert_eq!(
            w(r#"echo "$( (a) )x""#),
            ["echo", "$(", "(", "a", ")", ")", "x"]
        );
        assert_eq!(w(r#"echo "\$(id)" '$(id)'"#), ["echo", "$(id)", "$(id)"]);
        assert_eq!(w(r#"echo "$((1+2))" """#), ["echo", "$((1+2))", ""]);
    }

    #[test]
    fn a_windows_path_keeps_its_backslashes_in_the_second_reading() {
        let c = r#"echo x >> C:\ws\.govrun\p "C:\a\b" C:\\d"#;
        assert_eq!(
            shell_words(c),
            ["echo", "x", ">>", "C:ws.govrunp", r"C:\a\b", r"C:\d"]
        );
        assert_eq!(
            shell_words_keeping_backslashes(c),
            ["echo", "x", ">>", r"C:\ws\.govrun\p", r"C:\a\b", r"C:\\d"]
        );
    }

    #[test]
    fn short_names_are_told_from_plain_ones() {
        use std::path::{Component, Path};
        let short = |n: &str| {
            Path::new(n)
                .components()
                .any(|c| matches!(c, Component::Normal(_)) && crate::short_name(c))
        };
        for n in ["GOVRUN~1", "POLICY~1.TOM", "RUNNER~12"] {
            assert!(short(n), "{n}");
        }
        for n in [".govrun", "a~b", "x~", "notes~1a.txt", "~1x"] {
            assert!(!short(n), "{n}");
        }
    }
}
