//! The one waiting indicator: three dots that roll while something is in
//! flight (a model call, a tool call, a fetch), the state word beside them
//! and, from two seconds, the time so far. Drawn here and nowhere else;
//! the harness and the launcher both use these functions.

use std::time::Duration;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// The full dot: the text tone (the accent is the header's `◆` alone).
pub const DOT_FULL: Color = crate::theme::TEXT;
/// The half dots and the words: the secondary text tone.
pub const DOT_HALF: Color = crate::theme::SECONDARY;
/// The small dot: the muted text tone.
pub const DOT_SMALL: Color = crate::theme::MUTED;
const ACCENT: Color = DOT_FULL;
const SECONDARY: Color = DOT_HALF;
const MUTED: Color = DOT_SMALL;

/// The tick the Warden's face is drawn at: idle blinks, thinking pulses,
/// working scans; an ask, a block, a flag and done hold frame 0. On the
/// light theme the mascot is drawn still.
pub fn warden_tick(state: govrun_mascot::WardenState, tick: u32) -> u32 {
    use govrun_mascot::WardenState as W;
    match state {
        _ if crate::theme::light() => 0,
        W::Idle | W::Relaxed | W::Waiting | W::Tool | W::Sensor => tick,
        W::Ask | W::Blocked | W::Flagged | W::Done => 0,
    }
}

/// A call's duration as every row says it (the harness's transcript and
/// drawer, the launcher's column): `0.4 s` and `2.1 s` under ten seconds,
/// whole seconds under a minute, then `1.2 min`.
pub fn took_text(ms: u64) -> String {
    if ms < 10_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else if ms < 60_000 {
        format!("{} s", ms / 1000)
    } else {
        format!("{:.1} min", ms as f64 / 60_000.0)
    }
}

/// Ticks each frame holds on the 12 ticks/s app clock: four frames, one
/// sweep in about a second.
pub const TICKS_PER_FRAME: u32 = 3;
/// The time so far shows from this long in.
pub const SHOW_ELAPSED_FROM: Duration = Duration::from_secs(2);

/// How the dots are drawn: with colour, in ASCII (`o.. .o. ..o`), and
/// still (`GOVRUN_MASCOT=off` or `still`: frame 0 only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WaitStyle {
    pub color: bool,
    pub ascii: bool,
    pub still: bool,
}

impl WaitStyle {
    /// Colour, the terminal's glyphs, moving.
    pub fn colored() -> WaitStyle {
        WaitStyle {
            color: true,
            ascii: ascii_terminal(),
            still: false,
        }
    }
}

/// True when this terminal draws ASCII only (the mascot's own detection,
/// read once), unless a test forced the mode on this thread
/// ([`crate::glyphs::force`]).
pub fn ascii_terminal() -> bool {
    if let Some(ascii) = crate::glyphs::forced() {
        return ascii;
    }
    static ASCII: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASCII.get_or_init(|| govrun_mascot::GlyphSet::detect() == govrun_mascot::GlyphSet::Ascii)
}

/// Where the full dot is at `tick`: 0, 1, 2, 1, 0, … (a wave).
pub fn full_at(tick: u32, still: bool) -> usize {
    if still {
        return 0;
    }
    [0, 1, 2, 1][((tick / TICKS_PER_FRAME) % 4) as usize]
}

/// The three dots at `tick`: the full one in the accent, its neighbours
/// half in the secondary colour, the far one small and muted.
pub fn waiting_dots(tick: u32, style: WaitStyle) -> Vec<Span<'static>> {
    let full = full_at(tick, style.still);
    (0..3usize)
        .map(|i| {
            let far = i.abs_diff(full);
            let (glyph, ascii, color) = match far {
                0 => ("●", "o", ACCENT),
                1 => ("◦", ".", SECONDARY),
                _ => ("·", ".", MUTED),
            };
            let text = if style.ascii { ascii } else { glyph };
            let st = if style.color {
                Style::default().fg(crate::theme::themed(color))
            } else {
                Style::default()
            };
            Span::styled(text, st)
        })
        .collect()
}

/// `4 s`: whole seconds, shown from [`SHOW_ELAPSED_FROM`].
pub fn elapsed_text(elapsed: Option<Duration>) -> Option<String> {
    elapsed
        .filter(|e| *e >= SHOW_ELAPSED_FROM)
        .map(|e| format!("{} s", e.as_secs()))
}

/// The indicator: `●◦·  thinking`, `◦●◦  thinking · 4 s`, in colour with the
/// terminal's glyphs.
pub fn waiting_line(tick: u32, word: &str, elapsed: Option<Duration>) -> Line<'static> {
    waiting_line_with(tick, word, elapsed, WaitStyle::colored(), None)
}

/// [`waiting_line`] in `style`; with `width`, the time sits at the row's
/// right edge so the words never move as it grows.
pub fn waiting_line_with(
    tick: u32,
    word: &str,
    elapsed: Option<Duration>,
    style: WaitStyle,
    width: Option<usize>,
) -> Line<'static> {
    headed(waiting_dots(tick, style), word, elapsed, style, width)
}

/// `head`, two spaces, the word and the time (at `width`'s right edge).
fn headed(
    head: Vec<Span<'static>>,
    word: &str,
    elapsed: Option<Duration>,
    style: WaitStyle,
    width: Option<usize>,
) -> Line<'static> {
    let text = if style.color {
        Style::default().fg(crate::theme::themed(SECONDARY))
    } else {
        Style::default()
    };
    let mut spans = head;
    spans.push(Span::raw("  "));
    spans.push(Span::styled(word.to_string(), text));
    if let Some(t) = elapsed_text(elapsed) {
        let used: usize = spans.iter().map(|s| s.content.width()).sum();
        match width {
            Some(w) if used + 3 + t.width() <= w => {
                spans.push(Span::raw(" ".repeat(w - used - t.width())));
                spans.push(Span::styled(t, text));
            }
            _ => spans.push(Span::styled(format!(" · {t}"), text)),
        }
    }
    Line::from(spans)
}

/// [`waiting_line_with`] with `head` in place of the dots (the harness's
/// small Guardian strip): `head`, two spaces, the word, the time.
pub fn waiting_line_head(
    head: Vec<Span<'static>>,
    word: &str,
    elapsed: Option<Duration>,
    style: WaitStyle,
    width: Option<usize>,
) -> Line<'static> {
    headed(head, word, elapsed, style, width)
}

/// The glyphs of `line` as text (tests, captures).
pub fn plain(line: &Line) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// The colour of the dot at `i` (tests).
pub fn dot_color(line: &Line, i: usize) -> Option<Color> {
    line.spans.get(i).and_then(|s| s.style.fg)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLOR: WaitStyle = WaitStyle {
        color: true,
        ascii: false,
        still: false,
    };

    #[test]
    fn the_dots_roll_as_a_wave_three_ticks_a_frame() {
        // Fancy glyphs whatever the shell's terminal.
        crate::glyphs::force(Some(false));
        let frames: Vec<String> = (0..=12)
            .map(|t| plain(&waiting_line_with(t, "thinking", None, COLOR, None)))
            .collect();
        let want = [
            "●◦·",
            "●◦·",
            "●◦·",
            "◦●◦",
            "◦●◦",
            "◦●◦",
            "·◦●",
            "·◦●",
            "·◦●",
            "◦●◦",
            "◦●◦",
            "◦●◦",
            "●◦·",
        ];
        for (t, (f, w)) in frames.iter().zip(want).enumerate() {
            assert_eq!(f, &format!("{w}  thinking"), "tick {t}");
        }
        // Full in the accent, half secondary, small muted.
        let l = waiting_line_with(0, "thinking", None, COLOR, None);
        assert_eq!(dot_color(&l, 0), Some(ACCENT));
        assert_eq!(dot_color(&l, 1), Some(SECONDARY));
        assert_eq!(dot_color(&l, 2), Some(MUTED));
    }

    #[test]
    fn the_time_shows_from_two_seconds_at_the_right_edge() {
        // Fancy glyphs whatever the shell's terminal.
        crate::glyphs::force(Some(false));
        let at = |s: u64, w: Option<usize>| {
            plain(&waiting_line_with(
                0,
                "running bash",
                Some(Duration::from_millis(s)),
                COLOR,
                w,
            ))
        };
        assert_eq!(at(1_900, None), "●◦·  running bash");
        assert_eq!(at(4_200, None), "●◦·  running bash · 4 s");
        // Right-aligned: the word never moves as the time grows.
        let a = at(4_000, Some(30));
        let b = at(12_000, Some(30));
        assert_eq!((a.width(), b.width()), (30, 30));
        assert!(a.ends_with(" 4 s") && b.ends_with(" 12 s"), "{a:?} {b:?}");
        assert_eq!(a.find("running"), b.find("running"));
    }

    #[test]
    fn ascii_no_colour_and_still_forms() {
        // Fancy glyphs whatever the shell's terminal.
        crate::glyphs::force(Some(false));
        let ascii = WaitStyle {
            color: false,
            ascii: true,
            still: false,
        };
        let f: Vec<String> = [0, 3, 6]
            .iter()
            .map(|t| plain(&waiting_line_with(*t, "x", None, ascii, None)))
            .collect();
        assert_eq!(f, ["o..  x", ".o.  x", "..o  x"]);
        let l = waiting_line_with(0, "x", None, ascii, None);
        assert!(l.spans.iter().all(|s| s.style == Style::default()));
        // Still: one frame whatever the tick.
        let still = WaitStyle {
            still: true,
            ..COLOR
        };
        for t in 0..24 {
            assert_eq!(
                plain(&waiting_line_with(t, "x", None, still, None)),
                "●◦·  x"
            );
        }
    }
}
