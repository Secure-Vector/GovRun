//! One switch for every glyph the screens draw: in an ASCII terminal
//! ([`crate::ascii_terminal`], `GOVRUN_GLYPHS=ascii`) each fancy glyph
//! gives way to a plain one, and rounded frames to `+ - |`.

use ratatui::symbols::border;
use ratatui::widgets::{Block, BorderType};

use crate::waiting::ascii_terminal;

thread_local! {
    static FORCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Forces this thread's glyph mode (`Some(true)` ASCII, `Some(false)`
/// fancy) over the terminal's, read once; `None` gives it back. For
/// tests: the terminal's mode comes from the environment the tests run in.
pub fn force(ascii: Option<bool>) {
    FORCE.with(|f| f.set(ascii));
}

/// The mode [`force`] set on this thread, if any.
pub(crate) fn forced() -> Option<bool> {
    FORCE.with(|f| f.get())
}

/// `fancy`, or `plain` in an ASCII terminal.
pub fn glyph(fancy: &'static str, plain: &'static str) -> &'static str {
    glyph_in(ascii_terminal(), fancy, plain)
}

/// [`glyph`] for an explicit mode (tests: the terminal's mode is read once).
pub fn glyph_in(ascii: bool, fancy: &'static str, plain: &'static str) -> &'static str {
    if ascii { plain } else { fancy }
}

/// The frame an ASCII terminal draws: `+` corners, `-` and `|` sides.
pub const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

/// `block` with rounded corners, or the [`ASCII_BORDER`] in an ASCII
/// terminal.
pub fn rounded(block: Block<'_>) -> Block<'_> {
    rounded_in(ascii_terminal(), block)
}

/// `block` with its square frame as is, or the [`ASCII_BORDER`] in an
/// ASCII terminal.
pub fn square(block: Block<'_>) -> Block<'_> {
    square_in(ascii_terminal(), block)
}

/// [`square`] for an explicit mode.
pub fn square_in(ascii: bool, block: Block<'_>) -> Block<'_> {
    if ascii {
        block.border_set(ASCII_BORDER)
    } else {
        block
    }
}

/// [`rounded`] for an explicit mode.
pub fn rounded_in(ascii: bool, block: Block<'_>) -> Block<'_> {
    if ascii {
        block.border_set(ASCII_BORDER)
    } else {
        block.border_type(BorderType::Rounded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::Borders;

    #[test]
    fn force_overrides_the_terminal_on_this_thread() {
        force(Some(true));
        assert_eq!(glyph("◆", "*"), "*");
        assert!(ascii_terminal());
        force(Some(false));
        assert_eq!(glyph("◆", "*"), "◆");
        assert!(!ascii_terminal());
        force(None);
    }

    #[test]
    fn glyph_in_picks_by_mode() {
        assert_eq!(glyph_in(false, "◆", "*"), "◆");
        assert_eq!(glyph_in(true, "◆", "*"), "*");
    }

    #[test]
    fn square_in_draws_ascii_frames_in_ascii_mode() {
        for (ascii, corner) in [(false, "┌"), (true, "+")] {
            let mut t = Terminal::new(TestBackend::new(4, 3)).unwrap();
            t.draw(|f| {
                f.render_widget(
                    square_in(ascii, Block::default().borders(Borders::ALL)),
                    f.area(),
                )
            })
            .unwrap();
            assert_eq!(t.backend().buffer()[(0, 0)].symbol(), corner);
        }
    }

    #[test]
    fn rounded_in_draws_ascii_frames_in_ascii_mode() {
        for (ascii, corner) in [(false, "╭"), (true, "+")] {
            let mut t = Terminal::new(TestBackend::new(6, 3)).unwrap();
            t.draw(|f| {
                f.render_widget(
                    rounded_in(ascii, Block::default().borders(Borders::ALL)),
                    f.area(),
                )
            })
            .unwrap();
            let b = t.backend().buffer().clone();
            assert_eq!(b[(0, 0)].symbol(), corner);
            if ascii {
                for y in 0..3 {
                    for x in 0..6 {
                        assert!(b[(x, y)].symbol().is_ascii(), "{x},{y}");
                    }
                }
            }
        }
    }
}
