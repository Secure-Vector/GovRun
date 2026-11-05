//! A small line diff for the pane's edit and write rows: the changed lines
//! of a file, `-` for a line taken out and `+` for a line put in, grouped
//! into hunks headed `@@ line N`. No context lines; the full file stays on
//! disk and in its checkpoint.
//!
//! The common head and tail are trimmed first; the middle is matched by a
//! longest-common-subsequence table when it is small enough, else every
//! middle line counts as changed (still a correct diff, only a longer one).

/// Files above this are not diffed: the row says `diff too large`.
pub const DIFF_MAX_BYTES: usize = 2 * 1024 * 1024;

/// The largest middle (old lines times new lines) matched line by line.
const TABLE_MAX: usize = 4_000_000;

/// What a change looks like on the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineDiff {
    /// The diff lines, `@@`, `-` or `+` first, at most
    /// [`crate::CHANGE_DIFF_MAX`], and the number of lines past that.
    Lines(Vec<String>, usize),
    /// Either side is not UTF-8 text, or holds a NUL byte.
    Binary,
    /// Either side is over [`DIFF_MAX_BYTES`].
    TooLarge,
}

/// True when `bytes` reads as text: UTF-8 without a NUL.
pub fn is_text(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// The diff from `before` (`None`: the file did not exist) to `after`.
pub fn diff_bytes(before: Option<&[u8]>, after: &[u8]) -> LineDiff {
    let before = before.unwrap_or_default();
    if before.len() > DIFF_MAX_BYTES || after.len() > DIFF_MAX_BYTES {
        return LineDiff::TooLarge;
    }
    if !is_text(before) || !is_text(after) {
        return LineDiff::Binary;
    }
    // Checked above.
    let (Ok(b), Ok(a)) = (std::str::from_utf8(before), std::str::from_utf8(after)) else {
        return LineDiff::Binary;
    };
    let (lines, omitted) = diff_capped(b, a, crate::CHANGE_DIFF_MAX);
    LineDiff::Lines(lines, omitted)
}

/// One step of the edit script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Same,
    Del,
    Add,
}

/// The diff lines from `before` to `after` (CRLF read as LF).
pub fn diff_text(before: &str, after: &str) -> Vec<String> {
    diff_capped(before, after, usize::MAX).0
}

/// The first `max` diff lines from `before` to `after`, and the number
/// of lines past them (counted, never built).
pub fn diff_capped(before: &str, after: &str, max: usize) -> (Vec<String>, usize) {
    let b: Vec<&str> = before.lines().collect();
    let a: Vec<&str> = after.lines().collect();
    let head = b.iter().zip(&a).take_while(|(x, y)| x == y).count();
    let tail = b[head..]
        .iter()
        .rev()
        .zip(a[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (bm, am) = (&b[head..b.len() - tail], &a[head..a.len() - tail]);
    let ops = script(bm, am);
    // Walk the script, opening a hunk at each run of changes.
    let mut out = Vec::new();
    let mut omitted = 0usize;
    let mut emit = |line: &dyn Fn() -> String| {
        if out.len() < max {
            out.push(line());
        } else {
            omitted += 1;
        }
    };
    let (mut i, mut j) = (0usize, 0usize);
    let mut in_hunk = false;
    for op in ops {
        match op {
            Op::Same => {
                in_hunk = false;
                i += 1;
                j += 1;
            }
            Op::Del | Op::Add => {
                if !in_hunk {
                    emit(&|| format!("@@ line {}", head + j + 1));
                    in_hunk = true;
                }
                if op == Op::Del {
                    emit(&|| format!("-{}", bm[i]));
                    i += 1;
                } else {
                    emit(&|| format!("+{}", am[j]));
                    j += 1;
                }
            }
        }
    }
    (out, omitted)
}

/// The edit script for `b` to `a`: a longest common subsequence when the
/// table fits, else all of `b` out and all of `a` in.
fn script(b: &[&str], a: &[&str]) -> Vec<Op> {
    let (n, m) = (b.len(), a.len());
    if n == 0 || m == 0 || n.saturating_mul(m) > TABLE_MAX {
        let mut ops = vec![Op::Del; n];
        ops.extend(std::iter::repeat_n(Op::Add, m));
        return ops;
    }
    // `t[i][j]`: the common length of `b[i..]` and `a[j..]`, one flat row
    // per `i`.
    let w = m + 1;
    let mut t = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i * w + j] = if b[i] == a[j] {
                t[(i + 1) * w + j + 1] + 1
            } else {
                t[(i + 1) * w + j].max(t[i * w + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if b[i] == a[j] {
            ops.push(Op::Same);
            i += 1;
            j += 1;
        } else if t[(i + 1) * w + j] >= t[i * w + j + 1] {
            ops.push(Op::Del);
            i += 1;
        } else {
            ops.push(Op::Add);
            j += 1;
        }
    }
    ops.extend(std::iter::repeat_n(Op::Del, n - i));
    ops.extend(std::iter::repeat_n(Op::Add, m - j));
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_line_is_one_out_and_one_in() {
        let d = diff_text("a\nb\nc\n", "a\nB\nc\n");
        assert_eq!(d, vec!["@@ line 2", "-b", "+B"]);
    }

    #[test]
    fn separate_changes_are_separate_hunks() {
        let d = diff_text("1\n2\n3\n4\n5\n", "1\nx\n3\n4\ny\n");
        assert_eq!(d, vec!["@@ line 2", "-2", "+x", "@@ line 5", "-5", "+y"]);
    }

    #[test]
    fn a_new_file_is_all_added() {
        assert_eq!(
            diff_bytes(None, b"one\ntwo\n"),
            LineDiff::Lines(vec!["@@ line 1".into(), "+one".into(), "+two".into()], 0)
        );
    }

    #[test]
    fn inserted_lines_keep_the_rest() {
        let d = diff_text("a\nb\n", "a\nnew\nb\n");
        assert_eq!(d, vec!["@@ line 2", "+new"]);
    }

    #[test]
    fn binary_and_large_are_named() {
        assert_eq!(diff_bytes(Some(b"a\0b"), b"x"), LineDiff::Binary);
        assert_eq!(diff_bytes(Some(&[0xff, 0xfe]), b"x"), LineDiff::Binary);
        let big = vec![b'a'; DIFF_MAX_BYTES + 1];
        assert_eq!(diff_bytes(Some(&big), b"x"), LineDiff::TooLarge);
    }

    #[test]
    fn past_the_cap_lines_are_counted_not_built() {
        let after: String = (0..50).map(|i| format!("{i}\n")).collect();
        let (lines, omitted) = diff_capped("", &after, 10);
        assert_eq!(lines.len(), 10);
        assert_eq!(omitted, 41);
    }
}
