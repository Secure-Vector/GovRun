//! `govrun doctor`'s harness lines: the coverage marks, the gaps, how well
//! an agent can work in the tree and the one change that would help most,
//! from `govrun_sense::coverage`. Two things are the CLI's own: a brief
//! that parses but is still `govrun init`'s template reads `brief ·
//! template` with what to add (not `✗` with "no brief"), and long lines
//! wrap between words at [`WRAP`] columns, so a terminal never breaks one
//! mid-word.

use std::path::Path;

use govrun_agent::sense::coverage::{Coverage, Harnessability, Item};
use govrun_agent::sense::{BRIEF_PATH, Brief};

/// The width the harness lines are wrapped to.
pub const WRAP: usize = 80;

/// Where the value starts on the indented harness lines (`  gaps` …).
const LABEL_COLS: usize = 19;

/// True when the brief is a regular file that parses and holds nothing
/// beyond the template: no goal, no rule, no never-touch glob (what
/// `govrun_sense::coverage` needs before it ticks the brief).
pub fn brief_is_template(ws: &Path) -> bool {
    let p = ws.join(BRIEF_PATH);
    if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file()) {
        return false;
    }
    match Brief::load(ws) {
        Ok(Some(b)) => b.goal.trim().is_empty() && b.rules.is_empty() && b.never_touch.is_empty(),
        _ => false,
    }
}

/// What to do about a template-only brief (`.govrun/brief.md`), on its
/// own line; it fits the [`WRAP`] width after its label.
pub const TEMPLATE_BRIEF: &str = "template only · add a goal, a rule or a never-touch entry";

/// The harness lines for `ws`, unwrapped.
pub fn harness_lines(ws: &Path) -> Vec<String> {
    lines_for(
        &Coverage::of(ws),
        &Harnessability::of(ws),
        brief_is_template(ws),
    )
}

fn label(name: &str) -> String {
    format!("  {name:<w$}", w = LABEL_COLS - 2)
}

/// [`harness_lines`] from its parts (tests).
pub fn lines_for(c: &Coverage, h: &Harnessability, template: bool) -> Vec<String> {
    let template = template && c.items.contains(&(Item::Brief, false));
    let marks: Vec<String> = c
        .items
        .iter()
        .map(|(i, ok)| match (i, ok) {
            (Item::Brief, false) if template => "brief · template".to_string(),
            (i, ok) => format!("{} {}", i.label(), if *ok { "✓" } else { "✗" }),
        })
        .collect();
    let mut out = vec![format!(
        "harness coverage   {} of {}   {}",
        c.count(),
        c.items.len(),
        marks.join("  ")
    )];
    if template {
        out.push(format!("{}{TEMPLATE_BRIEF}", label("brief")));
    }
    let gaps: Vec<&str> = c
        .items
        .iter()
        .filter(|(i, ok)| !(*ok || (template && *i == Item::Brief)))
        .map(|(i, _)| i.gap())
        .collect();
    if !gaps.is_empty() {
        out.push(format!("{}{}", label("gaps"), gaps.join(" · ")));
    }
    out.push(h.line());
    if let Some(change) = h.one_change() {
        out.push(format!("{}{change}", label("one change")));
    }
    out
}

/// The language servers `lsp` found on `path` (the process PATH when
/// `None`), on one line.
pub fn lsp_line(path: Option<&std::ffi::OsStr>) -> String {
    let found = govrun_tools::tools::lsp::servers_found(path);
    if found.is_empty() {
        "language servers   none found · lsp is off, grep is the fallback".to_string()
    } else {
        format!("language servers   {}", found.join(", "))
    }
}

/// Where a wrapped line's continuation starts: after the label and the
/// run of spaces that follows it (`  gaps             `), else four.
fn hang(line: &str) -> usize {
    let start = line.len() - line.trim_start().len();
    let rest = &line[start..];
    match rest.find("  ") {
        Some(i) => {
            let after = &rest[i..];
            let col = start + i + (after.len() - after.trim_start().len());
            if col <= WRAP / 2 { col } else { 4 }
        }
        None => 4,
    }
}

/// `line` in pieces of at most `width` columns, broken only at spaces:
/// between ` · `-separated items when one fits, else between words. The
/// pieces after the first are indented under the value ([`hang`]). A word
/// longer than the width stays whole.
pub fn wrap(line: &str, width: usize) -> Vec<String> {
    let cols = |s: &str| unicode_width::UnicodeWidthStr::width(s);
    if cols(line) <= width {
        return vec![line.to_string()];
    }
    let indent = " ".repeat(hang(line));
    let mut out = Vec::new();
    let mut rest = line.to_string();
    let mut first = true;
    loop {
        let prefix = if first { "" } else { indent.as_str() };
        let full = format!("{prefix}{rest}");
        if cols(&full) <= width {
            out.push(full);
            break;
        }
        // The byte offsets in `rest` where a break may go, and whether it
        // is between items (` · ` or a run of spaces).
        let room = width.saturating_sub(cols(prefix));
        let mut best_item = None;
        let mut best_word = None;
        for (i, ch) in rest.char_indices() {
            if ch != ' ' || i == 0 {
                continue;
            }
            if cols(&rest[..i]) > room {
                break;
            }
            let item = rest[i..].starts_with(" · ")
                || rest[i..].starts_with("  ")
                || rest[..i].ends_with(" ·");
            if item {
                best_item = Some(i);
            }
            best_word = Some(i);
        }
        // An item break unless it leaves most of the line empty.
        let at = match (best_item, best_word) {
            (Some(i), Some(w)) if cols(&rest[..i]) * 2 >= room || i == w => Some(i),
            (_, w) => w,
        };
        let Some(at) = at else {
            // One word longer than the width: keep it whole.
            match rest.find(' ') {
                Some(i) => {
                    out.push(format!("{prefix}{}", &rest[..i]));
                    rest = rest[i..].trim_start().to_string();
                    first = false;
                    continue;
                }
                None => {
                    out.push(full);
                    break;
                }
            }
        };
        let head = rest[..at].trim_end().trim_end_matches(" ·").trim_end();
        out.push(format!("{prefix}{head}"));
        let tail = rest[at..].trim_start();
        rest = tail
            .strip_prefix("· ")
            .unwrap_or(tail)
            .trim_start()
            .to_string();
        first = false;
        if rest.is_empty() {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &[String]) -> Vec<String> {
        s.iter()
            .flat_map(|l| l.split_whitespace())
            .filter(|w| *w != "·")
            .map(str::to_string)
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn doctor_lists_the_servers_found() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for (name, mode) in [("gopls", 0o755), ("rust-analyzer", 0o644)] {
            let p = dir.path().join(name);
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let line = lsp_line(Some(dir.path().as_os_str()));
        assert_eq!(line, "language servers   gopls");
        let none = tempfile::tempdir().unwrap();
        assert!(lsp_line(Some(none.path().as_os_str())).contains("none found"));
        assert!(!line.contains("rust-analyzer"));
    }

    #[test]
    fn wrap_breaks_between_words_never_inside_one() {
        let gaps = "  gaps             no brief: every session starts without the project's rules · no type check: type errors will cost model turns · no hooks: nothing runs before commits";
        let out = wrap(gaps, WRAP);
        assert!(out.len() > 1, "{out:#?}");
        for l in &out {
            assert!(
                unicode_width::UnicodeWidthStr::width(l.as_str()) <= WRAP,
                "{l}"
            );
        }
        // Every word survives whole, in order.
        assert_eq!(words(&out), words(&[gaps.to_string()]));
        assert!(out.iter().any(|l| l.contains("gaps")));
        assert!(
            !out.iter()
                .any(|l| l.ends_with("ga") || l.trim_start().starts_with("ps"))
        );
        // Continuations sit under the value.
        for l in &out[1..] {
            assert!(l.starts_with(&" ".repeat(LABEL_COLS)), "{l:?}");
            assert!(!l[LABEL_COLS..].starts_with(' '), "{l:?}");
        }
        // Short lines are left alone.
        assert_eq!(wrap("brief ✓", WRAP), vec!["brief ✓".to_string()]);
        let long = "x".repeat(100);
        assert_eq!(wrap(&long, WRAP), vec![long.clone()]);
    }

    #[test]
    fn a_template_brief_reads_template_with_what_to_add() {
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let gov = ws.path().join(".govrun");
        std::fs::create_dir_all(&gov).unwrap();
        std::fs::write(
            gov.join("brief.md"),
            govrun_agent::sense::templates::brief(ws.path(), govrun_tui::PRODUCT),
        )
        .unwrap();
        assert!(brief_is_template(ws.path()));
        let lines = harness_lines(ws.path());
        assert!(lines[0].contains("brief · template"), "{lines:#?}");
        assert!(!lines[0].contains("brief ✗"), "{lines:#?}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("  brief ") && l.ends_with(TEMPLATE_BRIEF)),
            "{lines:#?}"
        );
        assert!(!lines.iter().any(|l| l.contains("no brief:")), "{lines:#?}");
        assert!(LABEL_COLS + TEMPLATE_BRIEF.chars().count() <= WRAP);

        // A goal ticks it.
        let text = std::fs::read_to_string(gov.join("brief.md"))
            .unwrap()
            .replacen("## Goal\n", "## Goal\n\nKeep the build green.\n", 1);
        std::fs::write(gov.join("brief.md"), text).unwrap();
        assert!(!brief_is_template(ws.path()));
        let lines = harness_lines(ws.path());
        assert!(lines[0].contains("brief ✓"), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("template")), "{lines:#?}");

        // No brief at all: the gap stays.
        std::fs::remove_file(gov.join("brief.md")).unwrap();
        assert!(!brief_is_template(ws.path()));
        let lines = harness_lines(ws.path());
        assert!(lines[0].contains("brief ✗"), "{lines:#?}");
        assert!(lines.iter().any(|l| l.contains("no brief:")), "{lines:#?}");
    }
}
