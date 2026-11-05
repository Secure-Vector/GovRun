//! The GovRun wordmark: two rows of half blocks in the accent, or the
//! name as one bold row without colour or glyph support.
//!
//! Earlier builds drew the name in a pixel font three rows tall. No
//! well-regarded terminal harness does that (see the visual-refresh spec),
//! and the block glyphs looked rough in terminals that take them from the
//! font, so the wordmark is now plain text: bold and accent-coloured with
//! colour, the bare word without. The line under it is text
//! ([`crate::HARNESS_BY`]).

use govrun_mascot::ColorMode;

/// Rows the block wordmark takes (half-block glyphs).
pub const GLYPH_ROWS: usize = 2;
/// Columns one glyph of the wordmark takes.
pub const GLYPH_COLS: usize = 4;
/// The word itself.
pub const WORDMARK_TEXT: &str = crate::brand::PRODUCT;
/// Rows the wordmark takes with colour and glyphs.
pub const WORDMARK_ROWS: usize = 2;
/// Rows the wordmark takes without colour or without glyph support.
pub const WORDMARK_ROWS_PLAIN: usize = 1;
/// Columns of the block wordmark.
pub const BLOCK_COLS: usize = 24;

/// The block wordmark's two rows, six letters of three columns and a gap.
pub const BLOCK_ROWS: [&str; 2] = ["█▀▀ █▀█ █ █ █▀▄ █ █ █▄ █", "█▄█ █▄█ ▀▄▀ █▀▄ █▄█ █ ▀█"];
const BLOCK_TOP: &str = BLOCK_ROWS[0];
const BLOCK_BOTTOM: &str = BLOCK_ROWS[1];

const ACCENT: (u8, u8, u8) = crate::welcome::ACCENT_RGB;

/// True when the wordmark draws as two rows of half blocks: with colour
/// and in a terminal that takes the glyphs.
pub fn wordmark_is_block(mode: ColorMode) -> bool {
    mode != ColorMode::None && crate::glyph("block", "plain") == "block"
}

/// Columns of the wordmark in `mode`: 24 as blocks, else the word.
pub fn wordmark_width_for(mode: ColorMode) -> usize {
    if wordmark_is_block(mode) {
        BLOCK_COLS
    } else {
        WORDMARK_TEXT.chars().count()
    }
}

/// Columns of the wordmark with colour in this terminal.
pub fn wordmark_width() -> usize {
    wordmark_width_for(ColorMode::TrueColor)
}

/// The wordmark rows: two rows of half blocks in the bold accent with
/// colour and glyphs; otherwise one bold text row (the bare word without
/// colour), each ending in a reset.
pub fn wordmark(mode: ColorMode) -> Vec<String> {
    if mode == ColorMode::None {
        return vec![WORDMARK_TEXT.to_string()];
    }
    let sgr = crate::caps::mode_sgr(mode, ACCENT);
    if !wordmark_is_block(mode) {
        return vec![format!("\x1b[1m{sgr}{WORDMARK_TEXT}\x1b[0m")];
    }
    [BLOCK_TOP, BLOCK_BOTTOM]
        .iter()
        .map(|r| format!("\x1b[1m{sgr}{r}\x1b[0m"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr as _;

    fn plain_width(s: &str) -> usize {
        govrun_mascot::strip_ansi(s).width()
    }

    #[test]
    fn heights_match_the_mode() {
        crate::glyphs::force(Some(false));
        assert_eq!(wordmark(ColorMode::TrueColor).len(), WORDMARK_ROWS);
        assert_eq!(wordmark(ColorMode::Ansi256).len(), 2);
        assert_eq!(wordmark(ColorMode::None).len(), WORDMARK_ROWS_PLAIN);
        assert_eq!(WORDMARK_ROWS_PLAIN, 1);
        crate::glyphs::force(None);
    }

    #[test]
    fn the_block_rows_are_twenty_four_columns() {
        crate::glyphs::force(Some(false));
        for mode in [ColorMode::TrueColor, ColorMode::Ansi256] {
            let rows = wordmark(mode);
            assert!(rows.iter().all(|r| plain_width(r) == 24), "{mode:?}");
            assert_eq!(govrun_mascot::strip_ansi(&rows[0]), BLOCK_TOP);
            assert_eq!(govrun_mascot::strip_ansi(&rows[1]), BLOCK_BOTTOM);
        }
        assert_eq!(wordmark_width(), 24);
        crate::glyphs::force(None);
    }

    #[test]
    fn the_wordmark_falls_back_to_one_row_when_narrow_or_without_glyphs() {
        crate::glyphs::force(Some(true));
        let rows = wordmark(ColorMode::TrueColor);
        assert_eq!(rows.len(), 1);
        assert_eq!(govrun_mascot::strip_ansi(&rows[0]), "GovRun");
        assert_eq!(wordmark_width(), 6);
        crate::glyphs::force(Some(false));
        assert_eq!(wordmark(ColorMode::None), vec!["GovRun".to_string()]);
        assert_eq!(wordmark_width_for(ColorMode::None), 6);
        crate::glyphs::force(None);
    }

    #[test]
    fn colour_modes_are_bold_and_accent_then_reset() {
        crate::glyphs::force(Some(false));
        for mode in [ColorMode::TrueColor, ColorMode::Ansi256] {
            for row in wordmark(mode) {
                assert!(row.starts_with("\x1b[1m"), "{row:?}");
                assert!(row.ends_with("\x1b[0m"), "{row:?}");
                assert!(row.contains("\x1b[38;"), "{row:?}");
            }
        }
        crate::glyphs::force(None);
    }
}
