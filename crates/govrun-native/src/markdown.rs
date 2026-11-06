//! The model's markdown as transcript rows: the renderer lives in
//! `govrun_tui::markdown` (the launcher draws with it too); this gives it
//! the pane's colours.

use crate::pane::{MUTED, Pal, SECONDARY, TEXT};
use ratatui::text::Line;

/// `text` as rows of at most `width` columns. Pure.
pub(crate) fn lines(text: &str, width: usize, p: Pal) -> Vec<Line<'static>> {
    govrun_tui::markdown::render(
        text,
        width,
        &govrun_tui::markdown::Styles {
            text: p.fg(TEXT),
            secondary: p.fg(SECONDARY),
            muted: p.fg(MUTED),
        },
    )
}

/// [`lines`] with the words muted (text a shell command printed).
pub(crate) fn lines_muted(text: &str, width: usize, p: Pal) -> Vec<Line<'static>> {
    govrun_tui::markdown::render(
        text,
        width,
        &govrun_tui::markdown::Styles {
            text: p.fg(MUTED),
            secondary: p.fg(SECONDARY),
            muted: p.fg(MUTED),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Modifier;

    fn t(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }
    fn all(text: &str, w: usize) -> Vec<String> {
        lines(text, w, Pal(true)).iter().map(t).collect()
    }
    fn span_of<'a>(l: &'a Line<'static>, s: &str) -> &'a ratatui::text::Span<'static> {
        l.spans.iter().find(|x| x.content.contains(s)).expect(s)
    }

    #[test]
    fn headings_drop_the_marks_and_are_bold() {
        let l = lines("intro\n## Plan **now**\ntext\n###### six", 40, Pal(true));
        let rows: Vec<String> = l.iter().map(t).collect();
        assert_eq!(rows, ["intro", "", "Plan now", "text", "", "six"]);
        assert!(
            l[2].spans
                .iter()
                .all(|s| s.style.add_modifier.contains(Modifier::BOLD))
        );
        assert_eq!(all("#nospace", 40), ["#nospace"]);
    }

    #[test]
    fn emphasis_and_inline_code_are_styled_and_unmatched_marks_stay() {
        let l = lines("a **b** __c__ *d* _e_ `f` g", 60, Pal(true));
        assert_eq!(t(&l[0]), "a b c d e f g");
        assert!(
            span_of(&l[0], "b")
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            span_of(&l[0], "c")
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            span_of(&l[0], "d")
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert!(
            span_of(&l[0], "e")
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert_eq!(span_of(&l[0], "f").style.fg, Pal(true).fg(SECONDARY).fg);
        assert_eq!(
            all("a **b and 2 * 3 and snake_case_x `y", 60),
            ["a **b and 2 * 3 and snake_case_x `y"]
        );
    }

    #[test]
    fn bullets_become_dots_and_wrapped_items_indent_to_the_text() {
        let dot = govrun_tui::glyph("• ", "- ");
        let ring = govrun_tui::glyph("◦ ", "* ");
        let rows = all("- one two three four\n  - nested\n1. first\n* star", 12);
        assert_eq!(rows[0], format!("{dot}one two"));
        assert_eq!(rows[1], "  three four");
        assert_eq!(rows[2], format!("  {ring}nested"));
        assert_eq!(rows[3], "1. first");
        assert_eq!(rows[4], format!("{dot}star"));
    }

    #[test]
    fn fenced_code_is_indented_unwrapped_and_the_fences_go() {
        let rows = all(
            "```rust\nlet x = 1;\nlet very_long_line_here = 2;\n```\nafter",
            12,
        );
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[0], "  let x = 1;");
        assert!(
            rows[1].starts_with("  let very_") && rows[1].ends_with(govrun_tui::glyph("…", "~"))
        );
        assert!(rows[1].chars().count() <= 12);
        assert_eq!(rows[2], "after");
    }

    #[test]
    fn quotes_rules_links_and_images_render() {
        let bar = govrun_tui::glyph("│ ", "| ");
        let rule = govrun_tui::glyph("─", "-").repeat(40);
        let rows = all(
            "> said it\n---\n***\n[docs](https://x.io) and ![logo](a/b.png)",
            40,
        );
        assert_eq!(
            rows,
            [
                format!("{bar}said it"),
                rule.clone(),
                rule,
                "docs (https://x.io) and logo (a/b.png)".to_string()
            ]
        );
    }
}
