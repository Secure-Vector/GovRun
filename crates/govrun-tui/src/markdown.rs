//! A small, deterministic markdown renderer for the text a model writes.
//!
//! Headings, bold, italic, inline code, bullet and numbered lists, fenced
//! code, quotes, rules, links and images, line by line. Tables and anything
//! else stay as typed. Pure: the same input gives the same lines. The
//! caller supplies the three styles it draws with.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// The styles a caller draws markdown with.
#[derive(Clone, Copy, Debug)]
pub struct Styles {
    pub text: Style,
    pub secondary: Style,
    pub muted: Style,
}

type Sc = (char, Style);

fn width_of(s: &[Sc]) -> usize {
    s.iter().map(|(c, _)| c.width().unwrap_or(0)).sum()
}

fn plain(s: &str, st: Style) -> Vec<Sc> {
    s.chars().map(|c| (c, st)).collect()
}

fn spans_of(parts: &[Sc]) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut cur = String::new();
    let mut cur_style: Option<Style> = None;
    for (c, st) in parts {
        if cur_style.is_some_and(|s| s != *st) {
            out.push(Span::styled(
                std::mem::take(&mut cur),
                cur_style.unwrap_or_default(),
            ));
        }
        cur_style = Some(*st);
        cur.push(*c);
    }
    if let Some(s) = cur_style {
        out.push(Span::styled(cur, s));
    }
    out
}

/// Cuts a word wider than `width` into pieces of at most `width` columns.
fn split_long(word: &[Sc], width: usize) -> Vec<Vec<Sc>> {
    let mut out = Vec::new();
    let mut cur: Vec<Sc> = Vec::new();
    let mut w = 0;
    for &(c, st) in word {
        let cw = c.width().unwrap_or(0);
        if w + cw > width && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            w = 0;
        }
        cur.push((c, st));
        w += cw;
    }
    out.push(cur);
    out
}

/// Wraps styled text on spaces, the way the plain transcript wraps.
fn wrap_styled(chars: &[Sc], width: usize) -> Vec<Vec<Sc>> {
    let width = width.max(1);
    let mut out: Vec<Vec<Sc>> = Vec::new();
    let mut line: Vec<Sc> = Vec::new();
    let mut lw = 0;
    for word in chars.split(|(c, _)| *c == ' ') {
        let ww = width_of(word);
        if lw > 0 && lw + 1 + ww > width {
            out.push(std::mem::take(&mut line));
            lw = 0;
        }
        if ww > width {
            if lw > 0 {
                out.push(std::mem::take(&mut line));
            }
            let mut parts = split_long(word, width);
            let last = parts.pop().unwrap_or_default();
            out.extend(parts);
            lw = width_of(&last);
            line = last;
            continue;
        }
        if lw > 0 {
            // The space between two styles carries neither's emphasis.
            let prev = line.last().map(|(_, s)| *s).unwrap_or_default();
            let st = match word.first() {
                Some((_, next)) if *next != prev => prev.remove_modifier(Modifier::all()),
                _ => prev,
            };
            line.push((' ', st));
            lw += 1;
        }
        line.extend_from_slice(word);
        lw += ww;
    }
    out.push(line);
    out
}

fn is_alnum(c: char) -> bool {
    c.is_alphanumeric()
}

/// `[text](url)` starting at `c[i] == '['`: (text range end, url range, end).
fn link_at(c: &[char], i: usize) -> Option<(usize, usize, usize)> {
    let close = (i + 1..c.len()).find(|&k| c[k] == ']')?;
    if close == i + 1 || c.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = (close + 2..c.len()).find(|&k| c[k] == ')')?;
    if end == close + 2 || c[close + 2..end].iter().any(|ch| ch.is_whitespace()) {
        return None;
    }
    Some((close, close + 2, end))
}

/// The inline marks of `c`, drawn over `base`.
fn inline(c: &[char], base: Style, st: &Styles) -> Vec<Sc> {
    let mut out: Vec<Sc> = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        match ch {
            '`' => {
                if let Some(j) = (i + 2..c.len()).find(|&k| c[k] == '`') {
                    out.extend(c[i + 1..j].iter().map(|&x| (x, st.secondary)));
                    i = j + 1;
                    continue;
                }
            }
            '!' if c.get(i + 1) == Some(&'[') => {
                if let Some((close, url, end)) = link_at(c, i + 1) {
                    let alt: String = c[i + 2..close].iter().collect();
                    let path: String = c[url..end].iter().collect();
                    out.extend(plain(&format!("{alt} ({path})"), st.muted));
                    i = end + 1;
                    continue;
                }
            }
            '[' => {
                if let Some((close, url, end)) = link_at(c, i) {
                    out.extend(inline(&c[i + 1..close], st.text, st));
                    let u: String = c[url..end].iter().collect();
                    out.extend(plain(&format!(" ({u})"), st.muted));
                    i = end + 1;
                    continue;
                }
            }
            '*' | '_' => {
                let prev_ok = ch == '*' || i == 0 || !is_alnum(c[i - 1]);
                let double = c.get(i + 1) == Some(&ch);
                if double {
                    let open_ok =
                        prev_ok && c.get(i + 2).is_some_and(|x| !x.is_whitespace() && *x != ch);
                    if open_ok
                        && let Some(k) = (i + 3..c.len().saturating_sub(1)).find(|&k| {
                            c[k] == ch
                                && c[k + 1] == ch
                                && !c[k - 1].is_whitespace()
                                && (ch == '*' || c.get(k + 2).is_none_or(|x| !is_alnum(*x)))
                        })
                    {
                        out.extend(inline(&c[i + 2..k], base.add_modifier(Modifier::BOLD), st));
                        i = k + 2;
                        continue;
                    }
                } else {
                    let open_ok = prev_ok && c.get(i + 1).is_some_and(|x| !x.is_whitespace());
                    if open_ok
                        && let Some(k) = (i + 2..c.len()).find(|&k| {
                            c[k] == ch
                                && !c[k - 1].is_whitespace()
                                && c.get(k + 1) != Some(&ch)
                                && c[k - 1] != ch
                                && (ch == '*' || c.get(k + 1).is_none_or(|x| !is_alnum(*x)))
                        })
                    {
                        out.extend(inline(
                            &c[i + 1..k],
                            base.add_modifier(Modifier::ITALIC),
                            st,
                        ));
                        i = k + 1;
                        continue;
                    }
                }
            }
            _ => {}
        }
        out.push((ch, base));
        i += 1;
    }
    out
}

fn clip_code(s: &str, cols: usize) -> String {
    let total: usize = s.chars().map(|c| c.width().unwrap_or(0)).sum();
    if total <= cols {
        return s.to_string();
    }
    let mut w = 0;
    let mut out = String::new();
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > cols {
            break;
        }
        w += cw;
        out.push(ch);
    }
    out.push_str(crate::glyph("…", "~"));
    out
}

/// One block line: `first` leads the first row, `rest` every other row.
fn block(
    out: &mut Vec<Line<'static>>,
    body: &[Sc],
    first: &[(String, Style)],
    rest: &[(String, Style)],
    width: usize,
) {
    let pw: usize = first
        .iter()
        .map(|(s, _)| s.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>())
        .sum();
    let cw = width.saturating_sub(pw).max(1);
    for (n, row) in wrap_styled(body, cw).into_iter().enumerate() {
        let lead = if n == 0 { first } else { rest };
        let mut spans: Vec<Span<'static>> = lead
            .iter()
            .filter(|(s, _)| !s.is_empty())
            .map(|(s, st)| Span::styled(s.clone(), *st))
            .collect();
        spans.extend(spans_of(&row));
        out.push(Line::from(spans));
    }
}

fn is_rule(t: &str) -> bool {
    let t = t.trim();
    t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*'))
}

/// A list item's marker.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Bullet,
    /// The number as typed, its `.` or `)`, and the list it belongs to.
    Num(u64, char, usize),
}

/// One source line, sorted. `depth` is how many list items it sits inside.
enum Blk {
    Code(String),
    Blank,
    Heading(String),
    Rule,
    Quote(usize, usize, String),
    Table(usize, Vec<String>),
    Item(usize, Mark, String),
    Para(usize, String),
}

/// `- `, `* `, `+ `, `12. ` or `3) ` at the start of `t`: the marker and the text after it.
fn list_mark(t: &str) -> Option<(Option<(u64, char)>, &str)> {
    for b in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(b) {
            return Some((None, rest));
        }
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if !(1..=9).contains(&digits) {
        return None;
    }
    let delim = t[digits..].chars().next()?;
    let rest = &t[digits + 1..];
    if (delim == '.' || delim == ')') && (rest.is_empty() || rest.starts_with(' ')) {
        return Some((Some((t[..digits].parse().ok()?, delim)), rest));
    }
    None
}

/// Leading tabs as four spaces, so a tab is one level like four spaces.
fn untab(raw: &str) -> String {
    let t = raw.trim_start_matches([' ', '\t']);
    let lead = &raw[..raw.len() - t.len()];
    let n: usize = lead.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum();
    format!("{}{t}", " ".repeat(n))
}

/// The lines of `text` sorted into blocks, list items with their level,
/// plus the widest number of each numbered list.
fn parse(text: &str) -> (Vec<Blk>, Vec<usize>) {
    let mut out = Vec::new();
    // Open items: (marker column in the source, ordered list id or None).
    let mut stack: Vec<(usize, Option<usize>)> = Vec::new();
    let mut digits: Vec<usize> = Vec::new();
    let mut in_fence = false;
    let mut table: Option<(usize, Vec<String>)> = None;
    for raw in text.split('\n') {
        let line = untab(raw);
        let t = line.trim_start();
        let ind = line.len() - t.len();
        if !in_fence && t.starts_with('|') {
            let depth = if ind > 0 {
                stack.iter().filter(|s| s.0 < ind).count()
            } else {
                0
            };
            table
                .get_or_insert((depth, Vec::new()))
                .1
                .push(t.to_string());
            continue;
        }
        if let Some((d, rows)) = table.take() {
            out.push(Blk::Table(d, rows));
        }
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            out.push(Blk::Code(raw.to_string()));
            continue;
        }
        if t.is_empty() {
            out.push(Blk::Blank);
            continue;
        }
        let hashes = t.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && (t.len() == hashes || t[hashes..].starts_with(' ')) {
            let body = t[hashes..].trim();
            if !body.is_empty() {
                stack.clear();
                out.push(Blk::Heading(body.to_string()));
                continue;
            }
        }
        if is_rule(t) {
            stack.clear();
            out.push(Blk::Rule);
            continue;
        }
        if let Some((num, body)) = list_mark(t) {
            // A marker two or more columns further in than the open item
            // nests under it; one within a column of it is its sibling.
            let mut sibling = None;
            while let Some(&(m, id)) = stack.last() {
                if ind + 2 <= m {
                    stack.pop();
                } else if ind < m + 2 {
                    sibling = Some(id);
                    stack.pop();
                    break;
                } else {
                    break;
                }
            }
            let level = stack.len();
            let mark = match num {
                None => {
                    stack.push((ind, None));
                    Mark::Bullet
                }
                Some((n, delim)) => {
                    let id = match sibling {
                        Some(Some(id)) => id,
                        _ => {
                            digits.push(0);
                            digits.len() - 1
                        }
                    };
                    digits[id] = digits[id].max(n.to_string().len());
                    stack.push((ind, Some(id)));
                    Mark::Num(n, delim, id)
                }
            };
            out.push(Blk::Item(level, mark, body.trim_start().to_string()));
            continue;
        }
        // An indented line under an open item continues it (or the item it
        // is indented under); a line at the margin ends the list.
        let depth = if ind > 0 {
            stack.iter().filter(|s| s.0 < ind).count()
        } else {
            0
        };
        stack.truncate(depth);
        if let Some(q) = t.strip_prefix('>') {
            let mut q = q;
            let mut nest = 1;
            while let Some(r) = q.trim_start().strip_prefix('>') {
                q = r;
                nest += 1;
            }
            let q = q.strip_prefix(' ').unwrap_or(q);
            out.push(Blk::Quote(depth, nest, q.to_string()));
            continue;
        }
        let body = if depth > 0 { t } else { &line };
        out.push(Blk::Para(depth, body.to_string()));
    }
    if let Some((d, rows)) = table {
        out.push(Blk::Table(d, rows));
    }
    (out, digits)
}

fn cols(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// The cells of a `| a | b |` row.
fn cells(row: &str) -> Vec<String> {
    let r = row.trim();
    let r = r.strip_prefix('|').unwrap_or(r);
    let r = r.strip_suffix('|').unwrap_or(r);
    r.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_divider(cells: &[String]) -> bool {
    cells.iter().all(|c| {
        !c.is_empty() && c.contains('-') && c.chars().all(|x| matches!(x, '-' | ':' | ' '))
    })
}

/// A pipe table as aligned columns; too wide for `width`, each row on
/// its own (wrapped) line with ` · ` between the cells.
fn table(out: &mut Vec<Line<'static>>, rows: &[String], pad: usize, width: usize, st: &Styles) {
    let rows: Vec<Vec<String>> = rows.iter().map(|r| cells(r)).collect();
    let header = rows.len() > 1 && is_divider(&rows[1]);
    let body: Vec<(bool, Vec<Vec<Sc>>)> = rows
        .iter()
        .enumerate()
        .filter(|(n, r)| !(*n == 1 && header) && !is_divider(r))
        .map(|(n, r)| {
            let base = if n == 0 && header {
                st.text.add_modifier(Modifier::BOLD)
            } else {
                st.text
            };
            let c = r
                .iter()
                .map(|c| inline(&c.chars().collect::<Vec<_>>(), base, st))
                .collect();
            (n == 0 && header, c)
        })
        .collect();
    let n = body.iter().map(|(_, r)| r.len()).max().unwrap_or(0);
    let mut w = vec![0; n];
    for (_, r) in &body {
        for (k, c) in r.iter().enumerate() {
            w[k] = w[k].max(width_of(c));
        }
    }
    let lead = vec![(" ".repeat(pad), st.text)];
    let total = pad + w.iter().sum::<usize>() + 2 * n.saturating_sub(1);
    if total > width {
        let hang = vec![(" ".repeat(pad + 2), st.text)];
        for (_, r) in &body {
            let mut line: Vec<Sc> = Vec::new();
            for (k, c) in r.iter().enumerate() {
                if k > 0 {
                    line.extend(plain(crate::glyph(" · ", " - "), st.muted));
                }
                line.extend_from_slice(c);
            }
            block(out, &line, &lead, &hang, width);
        }
        return;
    }
    for (head, r) in &body {
        let mut line: Vec<Sc> = plain(&" ".repeat(pad), st.text);
        for (k, c) in r.iter().enumerate() {
            if k > 0 {
                line.extend(plain("  ", st.text));
            }
            line.extend_from_slice(c);
            if k + 1 < r.len() {
                line.extend(plain(&" ".repeat(w[k] - width_of(c)), st.text));
            }
        }
        out.push(Line::from(spans_of(&line)));
        if *head {
            let rule = crate::glyph("─", "-");
            let parts: Vec<String> = w.iter().map(|x| rule.repeat(*x)).collect();
            out.push(Line::styled(
                format!("{}{}", " ".repeat(pad), parts.join("  ")),
                st.muted,
            ));
        }
    }
}

/// `text` as styled rows of at most `width` columns.
pub fn render(text: &str, width: usize, st: &Styles) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut out: Vec<Line<'static>> = Vec::new();
    let blank = |out: &Vec<Line<'static>>| {
        out.last()
            .is_none_or(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
    };
    let (blocks, digits) = parse(text);
    // The text column of each open list item, outermost first.
    let mut open: Vec<usize> = Vec::new();
    // Never indent past half the width: a narrow pane still hangs.
    let room = |c: usize| c.min(width / 2);
    let col_at = |open: &mut Vec<usize>, depth: usize| {
        open.truncate(depth);
        open.last().copied().unwrap_or(0)
    };
    for b in blocks {
        match b {
            Blk::Code(raw) => {
                let body = clip_code(&format!("  {raw}"), width);
                out.push(Line::styled(body, st.secondary));
            }
            Blk::Blank => out.push(Line::raw("")),
            Blk::Heading(body) => {
                open.clear();
                if !blank(&out) {
                    out.push(Line::raw(""));
                }
                let body: Vec<char> = body.chars().collect();
                let base = st.text.add_modifier(Modifier::BOLD);
                block(&mut out, &inline(&body, base, st), &[], &[], width);
            }
            Blk::Rule => {
                open.clear();
                out.push(Line::styled(crate::glyph("─", "-").repeat(width), st.muted));
            }
            Blk::Quote(depth, nest, q) => {
                let pad = " ".repeat(col_at(&mut open, depth));
                let q: Vec<char> = q.chars().collect();
                let lead = vec![(
                    format!("{pad}{}", crate::glyph("│ ", "| ").repeat(nest)),
                    st.muted,
                )];
                block(&mut out, &inline(&q, st.muted, st), &lead, &lead, width);
            }
            Blk::Table(depth, rows) => {
                let pad = col_at(&mut open, depth);
                table(&mut out, &rows, pad, width, st);
            }
            Blk::Item(level, mark, body) => {
                let col = room(col_at(&mut open, level));
                let marker = match mark {
                    Mark::Bullet => match level {
                        0 => crate::glyph("• ", "- "),
                        1 => crate::glyph("◦ ", "* "),
                        _ => crate::glyph("▪ ", "+ "),
                    }
                    .to_string(),
                    Mark::Num(n, delim, id) => {
                        format!("{n:>w$}{delim} ", w = digits[id])
                    }
                };
                let text_col = col + cols(&marker);
                open.push(text_col);
                let first = vec![(format!("{}{marker}", " ".repeat(col)), st.text)];
                let cont = vec![(" ".repeat(text_col), st.text)];
                let b: Vec<char> = body.chars().collect();
                block(&mut out, &inline(&b, st.text, st), &first, &cont, width);
            }
            Blk::Para(depth, body) => {
                let pad = vec![(" ".repeat(room(col_at(&mut open, depth))), st.text)];
                let b: Vec<char> = body.chars().collect();
                block(&mut out, &inline(&b, st.text, st), &pad, &pad, width);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn styles() -> Styles {
        Styles {
            text: Style::default().fg(Color::White),
            secondary: Style::default().fg(Color::Gray),
            muted: Style::default().fg(Color::DarkGray),
        }
    }

    fn text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn plain_text_wraps_like_the_plain_transcript() {
        let l = render("aaa bbb ccc", 7, &styles());
        assert_eq!(l.iter().map(text).collect::<Vec<_>>(), ["aaa bbb", "ccc"]);
        assert_eq!(l[0].spans.len(), 1);
    }

    #[test]
    fn identifiers_with_underscores_and_stars_in_sums_stay() {
        let l = render("use snake_case_name and 2 * 3 * 4 here", 80, &styles());
        assert_eq!(text(&l[0]), "use snake_case_name and 2 * 3 * 4 here");
    }

    fn rows(md: &str, w: usize) -> Vec<String> {
        render(md, w, &styles()).iter().map(text).collect()
    }

    const RAG: &str = "Sure, which do you mean?\n\n1. RAG in general: explaining it or helping you design one.\n2. A RAG feature inside this GovRun repo, such as retrieval over its docs or memory.\n3. Something you're building elsewhere, where you want a second pair of eyes on the design and the code.";
    const INDEXING: &str = "**Indexing (done ahead of time)**\n1. Load documents: PDFs, web pages, Markdown, code, database rows.\n2. Split them into chunks, often 200 to 800 tokens, with some overlap so context is not lost at the edges.";

    #[test]
    fn numbered_items_keep_their_numbers_and_wrap_under_the_text() {
        let r = rows(RAG, 80);
        assert_eq!(r[0], "Sure, which do you mean?");
        assert_eq!(r[1], "");
        assert_eq!(
            r[2],
            "1. RAG in general: explaining it or helping you design one."
        );
        assert_eq!(
            r[3],
            "2. A RAG feature inside this GovRun repo, such as retrieval over its docs or"
        );
        assert_eq!(r[4], "   memory.");
        assert!(r[5].starts_with("3. Something"));
        assert!(
            r[6].starts_with("   ") && !r[6].starts_with("    "),
            "{r:?}"
        );
        let r = rows(RAG, 120);
        assert_eq!(r.len(), 5, "{r:?}");
        assert!(r[4].starts_with("3. Something") && r[4].ends_with("the code."));
    }

    #[test]
    fn a_bold_line_keeps_the_list_straight_under_it() {
        let l = render(INDEXING, 80, &styles());
        let r: Vec<String> = l.iter().map(text).collect();
        assert_eq!(
            r,
            [
                "Indexing (done ahead of time)",
                "1. Load documents: PDFs, web pages, Markdown, code, database rows.",
                "2. Split them into chunks, often 200 to 800 tokens, with some overlap so context",
                "   is not lost at the edges.",
            ]
        );
        assert!(
            l[0].spans
                .iter()
                .all(|s| s.style.add_modifier.contains(Modifier::BOLD))
        );
        // A list straight after a paragraph line is still a list.
        assert_eq!(
            rows("Steps:\n- one\n2) two", 40),
            [
                "Steps:",
                format!("{}one", glyph("• ", "- ")).as_str(),
                "2) two"
            ]
        );
    }

    fn glyph(a: &'static str, b: &'static str) -> &'static str {
        crate::glyph(a, b)
    }

    #[test]
    fn bullets_nest_three_levels_by_the_source_indent() {
        let (a, b, c) = (glyph("• ", "- "), glyph("◦ ", "* "), glyph("▪ ", "+ "));
        let want = [
            format!("{a}one"),
            format!("  {b}two"),
            format!("    {c}three is long"),
            "      enough to wrap".to_string(),
            format!("{a}back"),
        ];
        assert_eq!(
            rows(
                "- one\n  - two\n    * three is long enough to wrap\n- back",
                22
            ),
            want
        );
        assert_eq!(
            rows(
                "- one\n    - two\n        + three is long enough to wrap\n+ back",
                22
            ),
            want
        );
        assert_eq!(
            rows(
                "- one\n\t- two\n\t\t- three is long enough to wrap\n* back",
                22
            ),
            want
        );
        // Under a number the bullets sit under the item's text.
        assert_eq!(
            rows("1. step\n   - detail", 40),
            ["1. step".to_string(), format!("   {b}detail")]
        );
    }

    #[test]
    fn numbers_past_nine_line_up_on_the_right() {
        let md: String = (1..=11).map(|n| format!("{n}. item {n}\n")).collect();
        let r = rows(&md, 40);
        assert_eq!(r[0], " 1. item 1");
        assert_eq!(r[8], " 9. item 9");
        assert_eq!(r[9], "10. item 10");
        assert_eq!(
            rows("9) nine\n10) ten wraps here", 12),
            [" 9) nine", "10) ten", "    wraps", "    here"]
        );
    }

    #[test]
    fn long_items_and_indented_paragraphs_hang_under_the_text() {
        let long = "- a long item that keeps going well past the edge of an eighty column terminal so it wraps\n  and a second paragraph line\n\n  after a blank, still the item\nback at the margin";
        let r = rows(long, 80);
        assert!(r[1].starts_with("  so") && r[1].ends_with("wraps"), "{r:?}");
        assert_eq!(r[2], "  and a second paragraph line");
        assert_eq!(r[3], "");
        assert_eq!(r[4], "  after a blank, still the item");
        assert_eq!(r[5], "back at the margin");
        assert!(r.iter().all(|x| x.chars().count() <= 80));
    }

    #[test]
    fn narrow_panes_still_hang_and_never_indent_past_half() {
        let r = rows("1. narrow widths keep the hanging indent too", 14);
        assert_eq!(
            r,
            [
                "1. narrow",
                "   widths keep",
                "   the hanging",
                "   indent too"
            ]
        );
        let deep = rows("- a\n  - b\n    - c\n      - d\n        - e words", 10);
        assert!(deep.iter().all(|x| x.chars().count() <= 10), "{deep:?}");
        assert!(
            deep.last().is_some_and(|x| x.starts_with("     ")),
            "{deep:?}"
        );
    }

    #[test]
    fn quotes_keep_the_bar_on_every_wrapped_row() {
        let bar = glyph("│ ", "| ");
        let r = rows("> a quote long enough to wrap\n> > nested", 16);
        assert_eq!(
            r,
            [
                format!("{bar}a quote long"),
                format!("{bar}enough to wrap"),
                format!("{bar}{bar}nested")
            ]
        );
        assert_eq!(
            rows("- item\n  > said", 20),
            [format!("{}item", glyph("• ", "- ")), format!("  {bar}said")]
        );
    }

    #[test]
    fn inline_styles_inside_items_lose_their_marks() {
        let l = render(
            "1. **bold** and *em* with `code` and [docs](https://x.io)",
            80,
            &styles(),
        );
        assert_eq!(
            text(&l[0]),
            "1. bold and em with code and docs (https://x.io)"
        );
        let bold = l[0]
            .spans
            .iter()
            .find(|s| s.content.contains("bold"))
            .unwrap();
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        let em = l[0]
            .spans
            .iter()
            .find(|s| s.content.contains("em"))
            .unwrap();
        assert!(em.style.add_modifier.contains(Modifier::ITALIC));
        assert!(!text(&l[0]).contains('*'));
    }

    #[test]
    fn pipe_tables_line_up_and_fall_back_to_one_row_a_line() {
        let md = "| Name | Size |\n|------|-----:|\n| a.rs | 12 |\n| **lib** | 3400 |";
        let rule = glyph("─", "-");
        assert_eq!(
            rows(md, 40),
            [
                "Name  Size".to_string(),
                format!("{}  {}", rule.repeat(4), rule.repeat(4)),
                "a.rs  12".into(),
                "lib   3400".into()
            ]
        );
        let r = rows(md, 8);
        assert!(
            r[0].starts_with("Name") && r[1].starts_with("  Size"),
            "{r:?}"
        );
        assert!(
            r.iter().all(|x| !x.contains('|') && x.chars().count() <= 8),
            "{r:?}"
        );
    }

    #[test]
    fn code_keeps_its_indentation_and_is_cut_not_wrapped() {
        let r = rows(
            "```\nfn main() {\n    let x = \"a long string that will not fit\";\n}\n```",
            30,
        );
        assert_eq!(r.len(), 3);
        assert_eq!(r[0], "  fn main() {");
        assert!(r[1].starts_with("      let x") && r[1].ends_with(glyph("…", "~")));
        assert_eq!(r[1].chars().count(), 30);
        assert_eq!(r[2], "  }");
    }

    #[test]
    fn headings_get_one_blank_line_before_them() {
        assert_eq!(
            rows("text\n### Head\n- a", 20),
            [
                "text".to_string(),
                "".into(),
                "Head".into(),
                format!("{}a", glyph("• ", "- "))
            ]
        );
        assert_eq!(rows("text\n\n# Head", 20), ["text", "", "Head"]);
    }
}
