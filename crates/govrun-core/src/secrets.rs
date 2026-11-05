//! Secret detection and redaction applied to every tool output before it
//! reaches the model, the spill store or the audit trail.

use std::sync::LazyLock;

use regex::Regex;

struct Pattern {
    kind: &'static str,
    re: Regex,
    /// Capture group holding the secret; 0 replaces the whole match.
    group: usize,
    /// Extra test on the secret text; a match failing it is left alone.
    accept: fn(&str) -> bool,
}

fn any(_: &str) -> bool {
    true
}

fn pat(kind: &'static str, re: &str, group: usize) -> Pattern {
    Pattern {
        kind,
        re: Regex::new(re).expect("secret pattern compiles"),
        group,
        accept: any,
    }
}

fn not_numeric(v: &str) -> bool {
    !v.chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Looks like a generated credential: 16+ characters, no spaces, letters
/// and digits mixed.
fn high_entropy(v: &str) -> bool {
    v.len() >= 16
        && v.chars().any(|c| c.is_ascii_alphabetic())
        && v.chars().any(|c| c.is_ascii_digit())
}

/// Names whose value is a secret wherever it is written: `password`,
/// `passwd`, `secret`, `token`, `api_key`, `apikey`, `access_key`,
/// `secret_key`, `private_key`, `auth_key`, and the same with a prefix
/// (`db_password`, `client_secret`, `github_token`). A bare `key` or
/// another `*_key` (`cache_key`, `sort_key`) is not one.
const KEY_NAMES: &str = r"(?:[a-z0-9_]*_)?(?:password|passwd|secret|token|api_?key|access_key|secret_key|private_key|auth_key)";

/// Not a number, and not only letters, `_` and `.` (a word, a type name
/// or a field path such as `self.secret`).
fn not_a_word(v: &str) -> bool {
    not_numeric(v)
        && !v
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '.'))
}

// Order matters: specific shapes first, generic assignments last, so a value
// already replaced by a specific kind is not counted twice.
static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    vec![
        // To the END line, or to the end of the text for a cut-off block.
        pat(
            "private-key",
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?:.*?-----END [A-Z0-9 ]*PRIVATE KEY-----|.*\z)",
            0,
        ),
        pat("anthropic", r"\bsk-ant-[A-Za-z0-9_\-]{8,}", 0),
        pat("openai", r"\bsk-(?:proj-)?[A-Za-z0-9_\-]{20,}", 0),
        // Access key ids: long-term (`AKIA`) and temporary (`ASIA`).
        pat("aws", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", 0),
        // Temporary session tokens by their fixed base64 prefixes, and any
        // value given as `X-Amz-Security-Token` (header or query string).
        pat(
            "aws-session",
            r"\b(?:IQoJb3JpZ2lu|FwoGZXIvYXdz|FQoGZXIvYXdz)[A-Za-z0-9+/=]{20,}",
            0,
        ),
        pat(
            "aws-session",
            r#"(?i)\bx-amz-security-token["']?[ \t]*[:=][ \t]*["']?([A-Za-z0-9+/=%]{16,})"#,
            1,
        ),
        pat(
            "github",
            r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
            0,
        ),
        pat("slack", r"\bxox[abp]-[A-Za-z0-9\-]{10,}", 0),
        pat("google", r"\bAIza[0-9A-Za-z_\-]{35}", 0),
        pat("stripe", r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{10,}", 0),
        // `scheme://user:password@host`: the password alone.
        pat(
            "url-password",
            r"(?i)\b[a-z][a-z0-9+.\-]*://[^\s/:@]*:([^\s/@]+)@",
            1,
        ),
        // `scheme://TOKEN@host`: a token as the whole user part, 20+
        // token characters (`git@github.com`, `user@host` stay).
        pat(
            "url-token",
            r"(?i)\b[a-z][a-z0-9+.\-]*://([A-Za-z0-9_\-]{20,})@",
            1,
        ),
        pat("bearer", r"(?i)\bbearer\s+([A-Za-z0-9._~+/=\-]{8,})", 1),
        // Command lines (a command shown in an ask, a receipt or on the
        // phone). `-u user:pass` / `--user user:pass` (curl, wget, httpie):
        // the password, unless it is a number (`docker run -u 1000:1000`).
        Pattern {
            accept: not_numeric,
            ..pat(
                "cli-password",
                r#"(?:^|[\s"'])(?:-u[ \t]*|--user(?:=|[ \t]+))["']?[^\s:"'@/]+:([^\s"']+)"#,
                1,
            )
        },
        // mysql-style `-p<password>`, attached, 6+ characters (`-p 8080`
        // and `-p80` stay as written). Known limit: `mysql -p word` with a
        // space is a password prompt and `word` the database, so the
        // space form is never redacted.
        pat(
            "cli-password",
            r#"\b(?:mysql|mysqldump|mysqladmin|mysqlimport|mysqlshow|mysqlcheck|mysqlpump|mariadb|mariadb-dump)\b[^\n|;&]*?[ \t]-p([^\s"'-][^\s"']{5,})"#,
            1,
        ),
        // `--password value`, `--passwd=value`, `--token`, `--api-key`.
        pat(
            "cli-password",
            r#"(?i)(?:^|[\s"'])--(?:password|passwd|token|api[-_]?key)(?:=|[ \t]+)["']?([^\s"'\-][^\s"']*)"#,
            1,
        ),
        // `Authorization: Basic …` (and a value with no scheme); the
        // bearer form is the bearer pattern's.
        Pattern {
            accept: |v| !v.eq_ignore_ascii_case("bearer"),
            ..pat(
                "authorization",
                r#"(?i)\bauthorization["']?[ \t]*:[ \t]*(?:(?:basic|digest|token)[ \t]+)?([^\s"'\[]{6,})"#,
                1,
            )
        },
        // Upper-case names (environment style): a value of 8+ characters
        // that is not just a number (`MAX_TOKENS=4096` is configuration).
        Pattern {
            accept: not_numeric,
            ..pat(
                "assignment",
                r#"\b[A-Z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD)[A-Z0-9_]*[ \t]*[=:][ \t]*["']?([^\s"'&;,\[][^\s"'&;,]{7,})"#,
                1,
            )
        },
        // Any other case: only a value that looks generated.
        Pattern {
            accept: high_entropy,
            ..pat(
                "assignment",
                &format!(
                    r#"(?i)\b{KEY_NAMES}["']?[ \t]*[=:][ \t]*["']?([A-Za-z0-9_\-+/=.]{{16,}})"#
                ),
                1,
            )
        },
        // JSON and YAML values under a secret's name, quoted: any value
        // that is not a number.
        Pattern {
            accept: not_numeric,
            ..pat(
                "key-name",
                &format!(r#"(?i)\b{KEY_NAMES}["']?[ \t]*[=:][ \t]*["']([^"'\s\[]{{8,}})["']"#),
                1,
            )
        },
        // Unquoted (`password: hunter2hunter2`): only a value that is not
        // a word, a type or a field path, so code and prose stay as written.
        Pattern {
            accept: not_a_word,
            ..pat(
                "key-name",
                &format!(
                    r#"(?i)\b{KEY_NAMES}["']?[ \t]*[=:][ \t]*([^\s"',;\[\](){{}}<>]{{8,}})(?:[\s"',;\]}}]|\z)"#
                ),
                1,
            )
        },
    ]
});

/// How much of one match the capture step reads. Finding matches is a
/// fast linear scan; reading the secret's group out of a match is slower,
/// so a match longer than this (a multi-megabyte run after a secret's
/// name) is judged on its first part only: a value redacted there is
/// redacted up to this length and the rest is left.
const WINDOW: usize = 8 * 1024;

/// Replaces every detected secret with `[redacted:<kind>]` and returns the
/// new text plus the number of replacements.
pub fn redact(text: &str) -> (String, u32) {
    let mut out = text.to_string();
    let mut count = 0u32;
    // A key pasted for this session (see [`crate::session_keys`]) is
    // redacted by its text first, whatever its shape.
    for v in crate::session_keys::values() {
        let n = out.matches(v.as_str()).count();
        if n > 0 {
            out = out.replace(v.as_str(), "[redacted:session-key]");
            count += n as u32;
        }
    }
    for p in PATTERNS.iter() {
        let mut next = String::new();
        let mut last = 0;
        for m in p.re.find_iter(&out) {
            let (from, to) = if p.group == 0 {
                (m.start(), m.end())
            } else {
                let mut end = m.end().min(m.start() + WINDOW);
                while !out.is_char_boundary(end) {
                    end -= 1;
                }
                let hay = &out[m.start()..end];
                match p.re.captures(hay).and_then(|c| c.get(p.group)) {
                    // A match longer than the window: the value runs on past
                    // what was read, so redact from where it starts to the
                    // end of the match, never leaving a tail in the clear.
                    Some(g) if m.end() - m.start() > WINDOW => (m.start() + g.start(), m.end()),
                    Some(g) => (m.start() + g.start(), m.start() + g.end()),
                    // The window cut the value off before its closing
                    // quote or terminator, so the group cannot be read:
                    // redact the whole match rather than leave a long
                    // secret in the clear.
                    None if m.end() - m.start() > WINDOW => (m.start(), m.end()),
                    None => continue,
                }
            };
            if !(p.accept)(&out[from..to]) {
                continue;
            }
            count += 1;
            next.push_str(&out[last..from]);
            next.push_str("[redacted:");
            next.push_str(p.kind);
            next.push(']');
            last = to;
        }
        if last > 0 {
            next.push_str(&out[last..]);
            out = next;
        }
    }
    (out, count)
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn a_key_pasted_for_the_session_is_redacted_by_its_text() {
        let key = "fake-T93-scrub-value";
        assert_eq!(redact(&format!("x {key} y")).1, 0, "no pattern knows it");
        assert!(crate::session_keys::set(
            "GOVRUN_T93_SCRUB_KEY",
            &crate::session_keys::SecretText::new(key.to_string())
        ));
        let (out, n) = redact(&format!("a {key} b {key}"));
        assert_eq!(n, 2);
        assert!(!out.contains(key), "{out}");
        assert!(out.contains("[redacted:session-key]"), "{out}");
    }

    // Fake values shaped only to match the patterns.
    #[test]
    fn aws_key_ids_and_session_tokens_are_redacted() {
        let token = format!("IQoJb3JpZ2luX2VjEFAKE{}", "a1B2c3D4".repeat(8));
        let cases = [
            ("id AKIAABCDEFGHIJKLMNOP end", "[redacted:aws]"),
            ("id ASIAABCDEFGHIJKLMNOP end", "[redacted:aws]"),
            (token.as_str(), "[redacted:aws-session]"),
            (
                "X-Amz-Security-Token: FAKEfakeFAKEfake1234%2B",
                "[redacted:aws-session]",
            ),
            (
                "?X-Amz-Security-Token=FAKEfakeFAKEfake1234&x=1",
                "[redacted:aws-session]",
            ),
        ];
        for (input, want) in cases {
            let (out, n) = redact(input);
            assert!(out.contains(want), "{input} -> {out}");
            assert!(n >= 1, "{input}");
            assert!(!out.contains("ABCDEFGHIJKLMNOP"), "{out}");
            assert!(!out.contains("FAKEfakeFAKEfake1234"), "{out}");
            assert!(!out.contains("a1B2c3D4a1B2"), "{out}");
        }
        // Not a key id: lower case, or too short.
        assert_eq!(redact("akiaabcdefghijklmnop ASIA1234").1, 0);
    }
}
