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

/// `text` as styled rows of at most `width` columns.
pub fn render(text: &str, width: usize, st: &Styles) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_fence = false;
    let blank = |out: &Vec<Line<'static>>| {
        out.last()
            .is_none_or(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
    };
    for raw in text.split('\n') {
        let t = raw.trim_start();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            let body = clip_code(&format!("  {raw}"), width);
            out.push(Line::styled(body, st.secondary));
            continue;
        }
        let indent = raw.len() - t.len();
        // Headings.
        let hashes = t.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && (t.len() == hashes || t[hashes..].starts_with(' ')) {
            let body: Vec<char> = t[hashes..].trim().chars().collect();
            if !body.is_empty() {
                if !blank(&out) {
                    out.push(Line::raw(""));
                }
                let base = st.text.add_modifier(Modifier::BOLD);
                block(&mut out, &inline(&body, base, st), &[], &[], width);
                continue;
            }
        }
        if is_rule(raw) {
            out.push(Line::styled(crate::glyph("─", "-").repeat(width), st.muted));
            continue;
        }
        if let Some(q) = t.strip_prefix('>') {
            let q: Vec<char> = q.strip_prefix(' ').unwrap_or(q).chars().collect();
            let lead = vec![(crate::glyph("│ ", "| ").to_string(), st.muted)];
            block(&mut out, &inline(&q, st.muted, st), &lead, &lead, width);
            continue;
        }
        if t.starts_with('|') {
            block(&mut out, &plain(raw, st.text), &[], &[], width);
            continue;
        }
        let bullet = ["- ", "* ", "+ "].iter().any(|b| t.starts_with(b));
        let digits = t.chars().take_while(char::is_ascii_digit).count();
        let ordered = digits > 0 && t[digits..].starts_with(". ");
        if bullet || ordered {
            let pad = " ".repeat(indent / 2 * 2);
            let (mark, body) = if bullet {
                (crate::glyph("• ", "- ").to_string(), &t[2..])
            } else {
                (t[..digits + 2].to_string(), &t[digits + 2..])
            };
            let rest = " ".repeat(mark.chars().map(|c| c.width().unwrap_or(0)).sum());
            let first = vec![(format!("{pad}{mark}"), st.text)];
            let cont = vec![(format!("{pad}{rest}"), st.text)];
            let b: Vec<char> = body.trim_start().chars().collect();
            block(&mut out, &inline(&b, st.text, st), &first, &cont, width);
            continue;
        }
        let b: Vec<char> = raw.chars().collect();
        block(&mut out, &inline(&b, st.text, st), &[], &[], width);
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
}
