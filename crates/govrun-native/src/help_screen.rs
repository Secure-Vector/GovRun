//! `/help`'s first screen: what GovRun does for you, grouped,
//! with the rows built into GovRun starred and a dated legend. The same
//! text shows in the transcript (`/help`), above the command palette
//! (`/` alone) and on the command line (`govrun help`, `govrun /help`).
//!
//! Plain text only here; the transcript and the palette colour a line by
//! its columns ([`line_parts`]): labels secondary, commands primary, the
//! star in the accent.

use unicode_width::UnicodeWidthStr;

/// The rows built into GovRun that the open-source harnesses checked do
/// not have. One list with [`STARS_CHECKED`], so both can be re-checked
/// and edited together.
pub const STARRED: &[&str] = &[
    "/cost",
    "floor",
    "/decide",
    "/receipt",
    "limit wait",
    "/remote",
];

/// When [`STARRED`] was last checked.
pub const STARS_CHECKED: &str = "October 2026";

/// The star that marks what only GovRun has: `*` in an ASCII terminal.
pub fn star() -> &'static str {
    govrun_tui::glyph("★", "*")
}

/// The star's legend line.
pub fn legend() -> String {
    format!(
        "{} built into {}; not in the open-source harnesses we checked, {STARS_CHECKED}",
        star(),
        govrun_tui::brand::PRODUCT
    )
}

/// The last line of the first screen.
pub const HELP_ALL_LINE: &str = "/help all · every command by group";

/// The width of the group column, and of group plus command columns.
pub const GROUP_W: usize = 25;
pub const TEXT_COL: usize = 37;
/// A row text longer than this wraps at the other rows' width.
const ROW_TEXT_MAX: usize = 60;
/// Columns from which the full clauses show.
const FULL_FROM: usize = 90;

/// One row: group label, command (or word), the full text, the short
/// text for narrow screens, and whether the text starts at the command
/// column (setup lines).
struct Row {
    group: &'static str,
    cmd: &'static str,
    full: &'static str,
    short: &'static str,
    wide: bool,
}

const fn row(
    group: &'static str,
    cmd: &'static str,
    full: &'static str,
    short: &'static str,
) -> Row {
    Row {
        group,
        cmd,
        full,
        short,
        wide: false,
    }
}

const ROWS: &[Row] = &[
    row(
        "Governed",
        "floor",
        "destructive commands refused, always on",
        "destructive commands refused",
    ),
    row(
        "",
        "/mode",
        "observe (record) or enforce (block, ask)",
        "observe (record) or enforce (block)",
    ),
    row(
        "",
        "/launcher",
        "on: sessions side by side + governance column",
        "on: sessions side by side",
    ),
    row(
        "",
        "",
        "off: back to the plain harness · status",
        "off: plain harness · status",
    ),
    row(
        "Decides",
        "/decide",
        "optional: a decision model beside your LLM (your own Jev or OpenAI key) answers one question with a choice, yes/no or a score, scores every approval ask, answers the low-risk ones within limits you set · /decide model picks it, /decide test tries it",
        "scores every ask · /decide model",
    ),
    row(
        "Undo and receipt",
        "/undo",
        "bring a file back · /checkpoints",
        "bring a file back",
    ),
    row(
        "",
        "/receipt",
        "what changed, decided, cost, learned",
        "what changed, cost, learned",
    ),
    row(
        "Context and spend",
        "/cost",
        "what this session saved and why",
        "what this session saved and why",
    ),
    row(
        "",
        "/compact",
        "fold older turns, keep working",
        "fold older turns, keep working",
    ),
    row(
        "",
        "/budget",
        "spend caps per session and month",
        "spend caps per session and month",
    ),
    row(
        "Works while you are away",
        "/queue",
        "line up tasks, run unattended",
        "line up tasks, run unattended",
    ),
    row(
        "",
        "limit wait",
        "resumes when the provider's limit resets",
        "resumes when the limit resets",
    ),
    row(
        "",
        "/remote",
        "approve from your phone over ntfy",
        "approve from your phone over ntfy",
    ),
    Row {
        group: "",
        cmd: "",
        full: "  setup: /remote setup, paste 3 lines into config,",
        short: "  setup: /remote setup, paste 3 lines in config,",
        wide: true,
    },
    Row {
        group: "",
        cmd: "",
        full: "  subscribe the ntfy app to the topic it prints",
        short: "  subscribe the ntfy app to the topic it prints",
        wide: true,
    },
    row(
        "Learns",
        "/memory",
        "facts kept per repository · lessons applied",
        "facts kept per repository",
    ),
];

fn pad(s: &str, w: usize) -> String {
    let n = s.width();
    format!("{s}{}", " ".repeat(w.saturating_sub(n)))
}

/// Words of `text` broken into lines of at most `w` columns.
fn wrap_words(text: &str, w: usize) -> Vec<String> {
    let w = w.max(8);
    let lead = text.len() - text.trim_start().len();
    let mut out: Vec<String> = Vec::new();
    let mut line = " ".repeat(lead);
    for word in text.split_whitespace() {
        let empty = line.trim().is_empty();
        if !empty && line.width() + 1 + word.width() > w {
            out.push(std::mem::take(&mut line));
        }
        if line.trim().is_empty() {
            line.push_str(word);
        } else {
            line.push(' ');
            line.push_str(word);
        }
    }
    out.push(line);
    out
}

/// The first screen for `width` columns as plain lines. `collapsed`
/// keeps the header, the starred rows, the legend and the pointer line
/// (the palette once a filter is typed).
pub fn first_screen(width: usize, collapsed: bool) -> Vec<String> {
    let full = width >= FULL_FROM;
    let tagline = if 9 + govrun_tui::TAGLINE.width() <= width {
        govrun_tui::TAGLINE
    } else {
        govrun_tui::TAGLINE_SHORT
    };
    let text_of = |r: &Row| if full { r.full } else { r.short };
    // A text longer than [`ROW_TEXT_MAX`] wraps at the others' width, so
    // the stars stay in one column.
    let text_w = ROWS
        .iter()
        .filter(|r| !r.wide && text_of(r).width() <= ROW_TEXT_MAX)
        .map(|r| text_of(r).width())
        .max()
        .unwrap_or(0);
    // Room for a text at the text column, with the star after it.
    let room = width.saturating_sub(TEXT_COL + 2).max(12);
    let text_w = text_w.min(room);
    let mut out = vec![format!("{} · {tagline}", govrun_tui::brand::PRODUCT)];
    if !collapsed {
        out.push(String::new());
    }
    for r in ROWS {
        let starred = STARRED.contains(&r.cmd);
        if collapsed && !starred {
            continue;
        }
        let group = if collapsed { "" } else { r.group };
        if r.wide {
            let parts = wrap_words(text_of(r), width.saturating_sub(GROUP_W).max(12));
            for (i, p) in parts.iter().enumerate() {
                let p = if i == 0 {
                    p.clone()
                } else {
                    format!("  {}", p.trim_start())
                };
                out.push(format!("{}{p}", " ".repeat(GROUP_W)).trim_end().to_string());
            }
            continue;
        }
        let mut parts = wrap_words(text_of(r), text_w);
        // A command wider than its column (a long name) stands on
        // its own line, its star there; the text starts below it.
        if r.cmd.width() >= TEXT_COL - GROUP_W {
            let head = format!("{}{}", pad(group, GROUP_W), r.cmd);
            let line = if starred {
                format!("{} {}", pad(&head, TEXT_COL + text_w), star())
            } else {
                head
            };
            out.push(line.trim_end().to_string());
            for p in parts {
                out.push(
                    format!("{}{p}", " ".repeat(TEXT_COL))
                        .trim_end()
                        .to_string(),
                );
            }
            continue;
        }
        if parts.is_empty() {
            parts.push(String::new());
        }
        for (i, p) in parts.iter().enumerate() {
            let head = if i == 0 {
                format!("{}{}", pad(group, GROUP_W), pad(r.cmd, TEXT_COL - GROUP_W))
            } else {
                " ".repeat(TEXT_COL)
            };
            let tail = if i == 0 && starred {
                format!("{} {}", pad(p, text_w), star())
            } else {
                p.clone()
            };
            out.push(format!("{head}{tail}").trim_end().to_string());
        }
    }
    out.push(String::new());
    for l in wrap_words(&legend(), width.max(20)) {
        out.push(l);
    }
    out.push(HELP_ALL_LINE.to_string());
    if collapsed {
        out.retain(|l| !l.is_empty());
    }
    out
}

/// How a piece of a first-screen line is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Primary,
    Secondary,
    Muted,
    Accent,
}

/// A line cut into coloured pieces: the header and pointer line primary,
/// the legend secondary with its star in the accent; a row's group label
/// secondary, command primary, text muted, trailing star accent.
pub fn line_parts(line: &str) -> Vec<(String, Tone)> {
    let chars: Vec<char> = line.chars().collect();
    let cut = |a: usize, b: usize| -> String {
        chars[a.min(chars.len())..b.min(chars.len())]
            .iter()
            .collect()
    };
    if line.starts_with(govrun_tui::brand::PRODUCT) || line.starts_with("/help all") {
        return vec![(line.to_string(), Tone::Primary)];
    }
    if let Some(rest) = line.strip_prefix(star()) {
        return vec![
            (star().to_string(), Tone::Accent),
            (rest.to_string(), Tone::Secondary),
        ];
    }
    if chars.len() <= GROUP_W || line.trim().is_empty() {
        return vec![(line.to_string(), Tone::Muted)];
    }
    let cmd_col = cut(GROUP_W, TEXT_COL);
    // A setup line starts two columns into the command column: all muted.
    if cmd_col.starts_with("  ") && !cmd_col.trim().is_empty() {
        return vec![
            (cut(0, GROUP_W), Tone::Secondary),
            (chars[GROUP_W..].iter().collect(), Tone::Muted),
        ];
    }
    // A command wider than its column (a long name) is primary to
    // its end.
    let cmd_end = chars[GROUP_W..]
        .iter()
        .position(|c| *c == ' ')
        .map_or(chars.len(), |i| GROUP_W + i)
        .max(TEXT_COL);
    let cmd_col = cut(GROUP_W, cmd_end);
    let mut parts = vec![(cut(0, GROUP_W), Tone::Secondary), (cmd_col, Tone::Primary)];
    let tail = format!(" {}", star());
    let (text, starred) = match line.strip_suffix(tail.as_str()) {
        Some(t) => (t.chars().skip(cmd_end).collect::<String>(), true),
        None => (cut(cmd_end, chars.len()), false),
    };
    parts.push((text, Tone::Muted));
    if starred {
        parts.push((tail, Tone::Accent));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slash::COMMANDS;

    #[test]
    fn at_80_columns_nothing_is_clipped_and_the_command_names_show() {
        let lines = first_screen(78, false);
        for l in &lines {
            assert!(l.width() <= 78, "{l}");
        }
        let all = lines.join("\n");
        for w in [
            "/cost",
            "/compact",
            "/budget",
            "/undo",
            "/receipt",
            "/queue",
            "/remote",
            "/mode",
            "/launcher",
            "/memory",
        ] {
            assert!(all.contains(w), "{w}\n{all}");
        }
        assert!(all.contains("on: sessions side by side"), "{all}");
        assert_eq!(
            lines[0],
            format!(
                "{} · {}",
                govrun_tui::brand::PRODUCT,
                govrun_tui::TAGLINE_SHORT
            )
        );
        assert_eq!(lines.last().map(String::as_str), Some(HELP_ALL_LINE));
    }

    #[test]
    fn at_120_columns_the_full_clauses_and_tagline_show() {
        let all = first_screen(118, false).join("\n");
        assert!(
            all.starts_with(&format!(
                "{} · {}",
                govrun_tui::brand::PRODUCT,
                govrun_tui::TAGLINE
            )),
            "{all}"
        );
        for c in [
            "bring a file back · /checkpoints",
            "resumes when the provider's limit resets",
            "on: sessions side by side + governance column",
            "facts kept per repository · lessons applied",
        ] {
            assert!(all.contains(c), "{c}\n{all}");
        }
    }

    #[test]
    fn every_slash_word_on_the_first_screen_is_a_command() {
        for w in [78, 118] {
            for l in first_screen(w, false) {
                for word in l.split_whitespace() {
                    let word = word.trim_end_matches([',', ';', ':']);
                    if word.starts_with('/') && word.len() > 1 {
                        assert!(
                            word == "/help" || COMMANDS.iter().any(|(c, _)| *c == word),
                            "{word} in {l}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_stars_and_the_legend_date_come_from_the_one_constant() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for w in [78, 118] {
            let lines = first_screen(w, false);
            let starred: Vec<&String> = lines.iter().filter(|l| l.ends_with(" ★")).collect();
            assert_eq!(starred.len(), STARRED.len(), "{starred:?}");
            for s in STARRED {
                assert!(starred.iter().any(|l| l[GROUP_W..].starts_with(s)), "{s}");
            }
            assert!(lines.iter().any(|l| l.contains(STARS_CHECKED)));
        }
    }

    #[test]
    fn collapsed_keeps_only_the_starred_rows() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let lines = first_screen(78, true);
        assert!(lines.len() <= 10, "{lines:#?}");
        assert_eq!(
            lines.iter().filter(|l| l.ends_with(" ★")).count(),
            STARRED.len()
        );
        assert!(!lines.iter().any(|l| l.contains("/compact")));
    }

    #[test]
    fn no_em_dash_no_other_product_names_and_colours_split_by_column() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let all = first_screen(118, false).join("\n");
        assert!(!all.contains('\u{2014}'), "{all}");
        let row = first_screen(118, false)
            .into_iter()
            .find(|l| l.contains("/receipt"))
            .unwrap();
        let parts = line_parts(&row);
        assert_eq!(parts[1].1, Tone::Primary);
        assert_eq!(parts[1].0.trim(), "/receipt");
        assert_eq!(parts.last().unwrap(), &(" ★".to_string(), Tone::Accent));
    }

    #[test]
    fn the_help_decides_row_names_decide_and_decide_model() {
        let r = ROWS
            .iter()
            .find(|r| r.group == "Decides")
            .expect("the Decides row");
        assert_eq!(r.cmd, "/decide");
        assert_eq!(
            r.full,
            "optional: a decision model beside your LLM (your own Jev or OpenAI key) answers one question with a choice, yes/no or a score, scores every approval ask, answers the low-risk ones within limits you set · /decide model picks it, /decide test tries it"
        );
        assert!(STARRED.contains(&"/decide"));
        for w in [78, 118] {
            let all = first_screen(w, false)
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(all.contains("scores every"), "{all}");
            assert!(all.contains("/decide model"), "{all}");
            assert!(!all.contains(concat!("/decision", "-model")), "{all}");
        }
    }
}
