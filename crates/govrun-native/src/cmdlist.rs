//! The command list under the cursor: from the first `/` it lists the
//! commands and filters them on every key (a prefix of the name first,
//! then a part of it, then its letters in order, then the help text),
//! and after `/mode ` and the like it lists the words the command takes,
//! each with what it does. One row per entry: `/name  [args]  help`.

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::pane::{GLYPH_SELECTED, MUTED, Pal, SECONDARY, TEXT};
use crate::slash;

/// Rows shown at once; the rest scroll.
pub const VISIBLE: usize = 8;

/// Below this width the help column goes: name and arguments only.
pub const NARROW: usize = 60;

/// The widest the arguments column gets before it is cut (a quarter of
/// the width below that).
const HINT_MAX: usize = 30;

/// One row: the name (a command or a word), what it takes, what it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub name: &'static str,
    pub hint: &'static str,
    pub desc: &'static str,
}

impl Row {
    /// A form row (`<what to achieve>`): what free text the command
    /// takes, shown first; picking it inserts nothing.
    pub fn is_hint(&self) -> bool {
        self.name.starts_with('<')
    }
}

/// What the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Commands matching the typed name.
    Commands,
    /// The words that can follow [`View::head`].
    Words,
    /// One row, the command being typed with its arguments: nothing to
    /// pick, the keys act as without the list.
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub kind: Kind,
    pub rows: Vec<Row>,
    /// The input before the word being typed, its space included
    /// (`/model cost `); empty for commands.
    pub head: String,
}

/// The commands for the typed `query` (`/` and the start of a name),
/// best first: the exact name, then names that start with it, contain
/// it, hold its letters in order, and last the ones whose help mentions
/// it. Within each, the most recently used (`mru`, newest last) first,
/// then the table's order. An empty name lists every command in the
/// `/help all` group order.
pub fn commands(query: &str, mru: &[String]) -> Vec<&'static str> {
    let q = query.trim_start_matches('/').to_lowercase();
    if q.is_empty() {
        let mut all: Vec<&'static str> = slash::PALETTE_GROUPS
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .collect();
        for (c, _) in slash::COMMANDS {
            if !all.contains(c) {
                all.push(c);
            }
        }
        return all;
    }
    let age = |c: &str| mru.iter().rposition(|m| m == c).map(|i| i + 1);
    let mut hits: Vec<(u8, std::cmp::Reverse<Option<usize>>, usize, &'static str)> =
        slash::COMMANDS
            .iter()
            .enumerate()
            .filter_map(|(i, (c, help))| {
                let name = c.trim_start_matches('/');
                let tier = if name == q {
                    0
                } else if name.starts_with(&q) {
                    1
                } else if name.contains(&q) {
                    2
                } else if crate::list::fuzzy_match(name, &q) {
                    3
                } else if help.to_lowercase().contains(&q) {
                    4
                } else {
                    return None;
                };
                Some((tier, std::cmp::Reverse(age(c)), i, *c))
            })
            .collect();
    hits.sort();
    hits.into_iter().map(|h| h.3).collect()
}

fn command_row(c: &'static str) -> Row {
    let help = slash::COMMANDS
        .iter()
        .find(|(n, _)| *n == c)
        .map_or("", |(_, h)| *h);
    Row {
        name: c,
        hint: slash::args_hint(c),
        desc: slash::short_help(help),
    }
}

/// The list for `input`, or `None` when it shows nothing: the input does
/// not start with `/`, holds a newline, or matches nothing; or it is a
/// command that takes nothing followed by a space.
pub fn view(input: &str, mru: &[String]) -> Option<View> {
    if !input.starts_with('/') || input.contains('\n') {
        return None;
    }
    let Some((head, tail)) = input.rsplit_once(' ') else {
        let rows: Vec<Row> = commands(input, mru).into_iter().map(command_row).collect();
        return (!rows.is_empty()).then(|| View {
            kind: Kind::Commands,
            rows,
            head: String::new(),
        });
    };
    let key = head.split_whitespace().collect::<Vec<_>>().join(" ");
    let tail_l = tail.to_lowercase();
    let rows: Vec<Row> = slash::arg_words(&key)
        .iter()
        // A form row (`<task>`) shows until text is typed.
        .filter(|(w, _, _)| {
            if w.starts_with('<') {
                tail_l.is_empty()
            } else {
                w.starts_with(&tail_l)
            }
        })
        .map(|&(name, hint, desc)| Row { name, hint, desc })
        .collect();
    if !rows.is_empty() {
        return Some(View {
            kind: Kind::Words,
            rows,
            head: format!("{head} "),
        });
    }
    // Typing a command's arguments: the command and what it takes.
    let cmd = input.split_whitespace().next()?;
    let row = command_row(slash::COMMANDS.iter().find(|(c, _)| *c == cmd)?.0);
    (!row.hint.is_empty()).then(|| View {
        kind: Kind::Info,
        rows: vec![row],
        head: String::new(),
    })
}

/// The first row shown so row `at` of `n` is in view, from the last
/// first row `top`.
pub fn window(at: usize, top: usize, n: usize) -> usize {
    let top = if at < top {
        at
    } else if at >= top + VISIBLE {
        at + 1 - VISIBLE
    } else {
        top
    };
    top.min(n.saturating_sub(VISIBLE))
}

/// Rows the list takes on screen for `v`: its shown rows and the `N more`
/// line.
pub fn height(v: &View) -> usize {
    v.rows.len().min(VISIBLE) + usize::from(v.rows.len() > VISIBLE)
}

/// `s` cut to `cols` columns, an ellipsis at the cut.
fn fit(s: &str, cols: usize) -> String {
    if s.width() <= cols {
        return s.to_string();
    }
    if cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > cols {
            break;
        }
        w += cw;
        out.push(ch);
    }
    out.push('…');
    out
}

/// The list's lines for `width` columns, row `at` selected (none when
/// `None`) and `top` the
/// first shown, with the row each line picks (`None` for the `N more`
/// line). Under [`NARROW`] columns the help column goes.
pub fn lines(
    v: &View,
    at: Option<usize>,
    top: usize,
    width: usize,
    p: Pal,
) -> (Vec<Line<'static>>, Vec<Option<usize>>) {
    let n = v.rows.len();
    let top = window(at.unwrap_or(0), top, n);
    let shown = &v.rows[top..(top + VISIBLE).min(n)];
    let lead_w = 2;
    let name_w = v.rows.iter().map(|r| r.name.width()).max().unwrap_or(0);
    let hint_w = v
        .rows
        .iter()
        .map(|r| r.hint.width())
        .max()
        .unwrap_or(0)
        .min(HINT_MAX.min((width / 4).max(12)));
    let narrow = width < NARROW;
    let pick = v.kind != Kind::Info;
    let mut out = Vec::new();
    let mut owner = Vec::new();
    for (k, r) in shown.iter().enumerate() {
        let i = top + k;
        let sel = pick && Some(i) == at;
        let lead = if sel {
            format!("{} ", govrun_tui::glyph(GLYPH_SELECTED, ">"))
        } else {
            "  ".to_string()
        };
        let mut room = width.saturating_sub(lead_w);
        let name = fit(r.name, room);
        room = room.saturating_sub(name_w.max(name.width()));
        let mut spans = vec![
            Span::raw(lead),
            Span::styled(
                format!("{name:<w$}", w = name_w.min(width.saturating_sub(lead_w))),
                p.bold(TEXT),
            ),
        ];
        if hint_w > 0 && room > 2 {
            let hint = fit(r.hint, hint_w.min(room - 2));
            room -= 2 + hint_w.min(room - 2);
            spans.push(Span::styled(
                format!("  {hint:<w$}", w = hint_w.min(width)),
                p.fg(MUTED),
            ));
        }
        if !narrow && !r.desc.is_empty() && room > 3 + 4 {
            spans.push(Span::styled(
                format!("   {}", fit(r.desc, room - 3)),
                p.fg(SECONDARY),
            ));
        }
        // Never past the width.
        let mut used = 0;
        spans.retain_mut(|s| {
            let w = s.content.width();
            if used >= width {
                return false;
            }
            if used + w > width {
                s.content = fit(&s.content, width - used).into();
            }
            used += s.content.width();
            true
        });
        if sel {
            crate::pane::select_row(&mut spans, width, p);
        }
        out.push(Line::from(spans));
        owner.push(pick.then_some(i));
    }
    if n > VISIBLE {
        let more = n - shown.len();
        out.push(Line::styled(
            fit(&format!("  {more} more"), width),
            p.fg(MUTED),
        ));
        owner.push(None);
    }
    (out, owner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn the_filter_ranks_prefix_then_substring_then_fuzzy_then_help() {
        let none: Vec<String> = Vec::new();
        // `/mo`: names that start with it first (`/model`, `/mode`,
        // `/mouse`), then `/memory` (m…o in order) and help mentions last.
        let mo = commands("/mo", &none);
        assert_eq!(mo[..3], ["/model", "/mode", "/mouse"]);
        let pos = |c: &str| mo.iter().position(|x| *x == c);
        // An exact name ranks first.
        assert_eq!(commands("/mode", &none)[0], "/mode");
        // Substring after prefix: `ost` is inside `/cost` only.
        let ost = commands("/ost", &none);
        assert_eq!(ost[0], "/cost");
        // Fuzzy after substring: `cpt` is c…p…t in `/checkpoints`.
        let cpt = commands("/cpt", &none);
        assert!(cpt.contains(&"/checkpoints"), "{cpt:?}");
        // The help text last: `spend` is in `/cost`'s help only.
        let spend = commands("/spend", &none);
        assert!(spend.contains(&"/cost"), "{spend:?}");
        // Tier order holds in one list: `/mouse` (prefix) before `/memory`
        // (fuzzy) before a help-only match.
        assert!(pos("/mouse") < pos("/memory"), "{mo:?}");
        let tiers = commands("/re", &none);
        let p = |c: &str| tiers.iter().position(|x| *x == c).unwrap();
        assert!(
            p("/resume") < p("/screens"),
            "prefix before substring: {tiers:?}"
        );
        // Nothing matches: no rows.
        assert!(commands("/zzzqx", &none).is_empty());
        // The most recently used goes first within its tier only.
        let mru = vec!["/mouse".to_string()];
        assert_eq!(commands("/mo", &mru)[0], "/mouse");
        assert_eq!(commands("/mode", &mru)[0], "/mode", "exact still first");
    }

    #[test]
    fn an_empty_filter_lists_every_command_in_help_all_order() {
        let all = commands("/", &["/cost".to_string()]);
        assert_eq!(all.len(), slash::COMMANDS.len());
        let groups: Vec<&str> = slash::PALETTE_GROUPS
            .iter()
            .flat_map(|(_, n)| n.iter().copied())
            .collect();
        assert_eq!(all[..groups.len()], groups[..]);
        assert_eq!(all[0], "/model", "group order, the MRU aside");
    }

    #[test]
    fn the_window_scrolls_through_forty_rows() {
        let n = 40;
        let mut top = 0;
        for at in 0..n {
            top = window(at, top, n);
            assert!(at >= top && at < top + VISIBLE, "{at} {top}");
        }
        assert_eq!(top, n - VISIBLE);
        // Back up to the first.
        for at in (0..n).rev() {
            top = window(at, top, n);
            assert!(at >= top && at < top + VISIBLE);
        }
        assert_eq!(top, 0);
        // A short list never scrolls.
        assert_eq!(window(3, 2, 5), 0);
        // Drawn: eight rows and the count of the rest.
        let rows: Vec<Row> = (0..n)
            .map(|_| Row {
                name: "/x",
                hint: "",
                desc: "d",
            })
            .collect();
        let v = View {
            kind: Kind::Commands,
            rows,
            head: String::new(),
        };
        let (l, owner) = lines(&v, Some(20), 0, 80, Pal(false));
        assert_eq!(l.len(), VISIBLE + 1);
        assert_eq!(text(&l[VISIBLE]).trim(), "32 more");
        assert_eq!(owner[0], Some(13));
        assert_eq!(owner[VISIBLE - 1], Some(20));
        assert_eq!(owner[VISIBLE], None);
        assert_eq!(height(&v), VISIBLE + 1);
    }

    #[test]
    fn words_after_a_command_come_with_their_meaning() {
        let v = view("/mode ", &[]).unwrap();
        assert_eq!(v.kind, Kind::Words);
        assert_eq!(v.head, "/mode ");
        let names: Vec<&str> = v.rows.iter().map(|r| r.name).collect();
        assert_eq!(names, ["observe", "enforce"]);
        assert!(v.rows.iter().all(|r| !r.desc.is_empty()));
        assert_eq!(view("/mode e", &[]).unwrap().rows[0].name, "enforce");
        for head in [
            "/model",
            "/transcript",
            "/auto",
            "/notify",
            "/voice",
            "/permissions",
            "/mcp",
            "/remote",
            "/model cost",
            "/permissions bash",
        ] {
            let v = view(&format!("{head} "), &[]).expect(head);
            assert_eq!(v.kind, Kind::Words, "{head}");
        }
        // A word typed past every match: the command and what it takes.
        let i = view("/mode loud", &[]).unwrap();
        assert_eq!(i.kind, Kind::Info);
        assert_eq!(i.rows[0].name, "/mode");
        // A command that takes nothing, then a space: no list.
        assert!(view("/cost ", &[]).is_none());
        assert!(view("hello /mo", &[]).is_none());
        assert!(view("/mo\nx", &[]).is_none());
    }

    #[test]
    fn a_command_that_takes_free_text_shows_its_form_first() {
        let names = |i: &str| -> Vec<&str> {
            view(i, &[]).map_or(Vec::new(), |v| v.rows.iter().map(|r| r.name).collect())
        };
        assert_eq!(names("/goal "), ["<what to achieve>", "off"]);
        let g = view("/goal ", &[]).unwrap();
        assert!(g.rows[0].is_hint() && !g.rows[1].is_hint());
        assert_eq!(g.rows[0].hint, "--check \"<command>\"");
        assert_eq!(g.rows[0].desc, "keep working until the check passes");
        // Typing filters the words; the form row goes once text is typed.
        assert_eq!(names("/goal o"), ["off"]);
        assert_eq!(names("/budget ")[..2], ["<usd>", "off"]);
        assert_eq!(names("/queue ")[0], "<task>");
        assert_eq!(names("/decide ")[0], "<question>");
        assert_eq!(names("/help ")[0], "<command>");
        assert_eq!(names("/copy ")[0], "<n>");
        assert_eq!(
            names("/schedule-task "),
            ["every", "in", "at", "list", "stop", "resume"]
        );
        // Every form row says what it is for.
        for (head, words) in slash::ARGS {
            for (w, hint, desc) in *words {
                if w.starts_with('<') {
                    assert!(!hint.is_empty() && !desc.is_empty(), "{head} {w}");
                }
            }
        }
    }

    #[test]
    fn every_word_that_needs_nothing_more_parses() {
        for (head, words) in slash::ARGS {
            for (w, hint, _) in *words {
                let line = format!("{head} {w}");
                let more = !hint.is_empty() || !slash::arg_words(&line).is_empty();
                if !more && *head != "/permissions" {
                    assert!(slash::parse(&line).is_ok(), "{line}");
                }
            }
        }
        for (w, _, _) in slash::PERMISSION_SETTINGS {
            assert!(
                slash::parse(&format!("/permissions bash {w}")).is_ok(),
                "{w}"
            );
        }
        for (c, _) in slash::HINTS {
            assert!(slash::COMMANDS.iter().any(|(n, _)| n == c), "{c}");
        }
    }

    #[test]
    fn a_narrow_list_drops_the_help_column() {
        govrun_tui::glyphs::force(Some(false));
        let v = view("/mo", &[]).unwrap();
        let (wide, _) = lines(&v, Some(0), 0, 100, Pal(false));
        let row = text(&wide[0]);
        assert!(
            row.contains("/model") && row.contains("pick a model"),
            "{row:?}"
        );
        assert!(row.contains("[<name>|confirm|cost]"), "{row:?}");
        let (narrow, _) = lines(&v, Some(0), 0, 50, Pal(false));
        let row = text(&narrow[0]);
        assert!(
            row.contains("/model") && !row.contains("pick a model"),
            "{row:?}"
        );
        for w in [80usize, 59, 40, 20, 8, 3] {
            let (l, _) = lines(&v, Some(1), 0, w, Pal(true));
            for x in &l {
                assert!(text(x).width() <= w, "{w}: {:?}", text(x));
            }
        }
    }
}
