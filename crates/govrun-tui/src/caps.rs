//! The one capability decision ([`TermCaps`], from `govrun-mascot`) applied
//! to everything GovRun colours: the escape strings this crate writes, and
//! a ratatui buffer pass for full-screen panes, so a colour built anywhere
//! (a theme token, a constant, a mascot cell) is drawn no deeper than the
//! terminal shows. `COLORTERM=truecolor`/`24bit` keeps 24-bit colour; a
//! 256-colour terminal gets the nearest xterm index; a 16-colour one the
//! nearest system colour; `NO_COLOR` and `TERM=dumb` get none.

use govrun_mascot::{ColorDepth, ColorMode, GlyphSet, Paint, TermCaps};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

/// The caps for this process (environment and stdout), the same decision
/// `color_enabled()` and `ColorMode::detect()` make.
pub fn term_caps() -> TermCaps {
    TermCaps::detect()
}

/// The foreground escape for `rgb` in a frame colour `mode`.
pub(crate) fn mode_sgr(mode: ColorMode, rgb: (u8, u8, u8)) -> String {
    // A role's dark value takes its light one under the light theme.
    let rgb = match crate::theme::light_rgb(rgb) {
        Some(l) if crate::theme::light() => l,
        _ => rgb,
    };
    TermCaps {
        depth: ColorDepth::from(mode),
        glyphs: GlyphSet::Quadrants,
        plain: false,
    }
    .sgr(rgb, false)
}

fn to_color(p: Paint) -> Color {
    match p {
        Paint::Default => Color::Reset,
        Paint::Indexed(i) => Color::Indexed(i),
        Paint::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// `c` as `caps` draw it: RGB quantised to the terminal's depth, 256-colour
/// indexes mapped to the system colours in 16 colours, and the default
/// colour for everything without colour.
pub fn caps_color(caps: TermCaps, c: Color) -> Color {
    match c {
        Color::Reset => Color::Reset,
        Color::Rgb(r, g, b) => to_color(caps.paint((r, g, b))),
        Color::Indexed(i) => to_color(caps.paint_indexed(i)),
        named if caps.color() => named,
        _ => Color::Reset,
    }
}

/// Applies `caps` to every cell of `area` in place (foreground, background
/// and underline colour). A pane calls it once after drawing.
pub fn apply_caps(buf: &mut Buffer, area: Rect, caps: TermCaps) {
    let area = area.intersection(buf.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buf[(x, y)];
            cell.fg = caps_color(caps, cell.fg);
            cell.bg = caps_color(caps, cell.bg);
            cell.underline_color = caps_color(caps, cell.underline_color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    fn caps(vars: &'static [(&'static str, &'static str)]) -> TermCaps {
        TermCaps::from_env(
            &move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            },
            true,
        )
    }

    const XTERM256: &[(&str, &str)] = &[("TERM", "xterm-256color")];
    const TRUECOLOR: &[(&str, &str)] = &[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];
    const LINUX: &[(&str, &str)] = &[("TERM", "linux")];
    const DUMB: &[(&str, &str)] = &[("TERM", "dumb")];

    /// The app's dark-theme tokens (the view's theme and the pane's
    /// constants), accent teal the one accent.
    const THEME: [(u8, u8, u8); 23] = [
        (0x0e, 0x12, 0x18),
        (0x12, 0x17, 0x1e),
        (0x1a, 0x20, 0x29),
        (0x18, 0x2a, 0x2e),
        (0x23, 0x2a, 0x33),
        (0x30, 0x38, 0x44),
        (0xee, 0xf2, 0xf7),
        (0xae, 0xb7, 0xc2),
        (0x7f, 0x8a, 0x97),
        (0x5e, 0xad, 0xb8),
        (0x4a, 0x8b, 0x96),
        (0x10, 0xb9, 0x81),
        (0xf5, 0x9e, 0x0b),
        (0xef, 0x44, 0x44),
        (0x3b, 0x82, 0xf6),
        (0xf9, 0x73, 0x16),
        (0x60, 0xa5, 0xfa),
        (0xa3, 0xe6, 0x35),
        (0xc2, 0x6d, 0x3c),
        (0x10, 0xa3, 0x7f),
        (0x42, 0x85, 0xf4),
        (0x2d, 0xd4, 0xbf),
        crate::welcome::MUTED_RGB,
    ];

    /// Every colour a theme can produce: the tokens, an RGB lattice, every
    /// index and every named colour.
    fn every_colour() -> Vec<Color> {
        let mut all: Vec<Color> = THEME.iter().map(|&(r, g, b)| Color::Rgb(r, g, b)).collect();
        for r in (0..=255u8).step_by(15) {
            for g in (0..=255u8).step_by(15) {
                for b in (0..=255u8).step_by(15) {
                    all.push(Color::Rgb(r, g, b));
                }
            }
        }
        all.extend((0..=255u8).map(Color::Indexed));
        all.extend([
            Color::Reset,
            Color::Black,
            Color::Red,
            Color::Green,
            Color::Yellow,
            Color::Blue,
            Color::Magenta,
            Color::Cyan,
            Color::Gray,
            Color::DarkGray,
            Color::LightRed,
            Color::LightGreen,
            Color::LightYellow,
            Color::LightBlue,
            Color::LightMagenta,
            Color::LightCyan,
            Color::White,
        ]);
        all
    }

    /// A buffer painted with every colour, then passed through `caps`.
    fn painted(caps: TermCaps) -> Buffer {
        let all = every_colour();
        let area = Rect::new(0, 0, 64, (all.len() as u16).div_ceil(64));
        let mut buf = Buffer::empty(area);
        for (i, c) in all.iter().enumerate() {
            let (x, y) = ((i % 64) as u16, (i / 64) as u16);
            buf[(x, y)].set_style(Style::default().fg(*c).bg(*c).underline_color(*c));
        }
        apply_caps(&mut buf, area, caps);
        buf
    }

    fn colours(buf: &Buffer) -> impl Iterator<Item = Color> + '_ {
        buf.content
            .iter()
            .flat_map(|c| [c.fg, c.bg, c.underline_color])
    }

    #[test]
    fn xterm_256_without_colorterm_draws_no_rgb() {
        let buf = painted(caps(XTERM256));
        assert!(!colours(&buf).any(|c| matches!(c, Color::Rgb(..))));
        // The accent keeps its hue: teal 73.
        assert_eq!(
            caps_color(caps(XTERM256), Color::Rgb(0x5e, 0xad, 0xb8)),
            Color::Indexed(73)
        );
    }

    #[test]
    fn colorterm_truecolor_keeps_rgb() {
        let buf = painted(caps(TRUECOLOR));
        assert!(colours(&buf).any(|c| c == Color::Rgb(0x5e, 0xad, 0xb8)));
    }

    #[test]
    fn a_dumb_terminal_draws_no_colour_at_all() {
        let c = caps(DUMB);
        assert!(c.plain && !c.alternate_screen() && !c.mouse());
        assert!(colours(&painted(c)).all(|c| c == Color::Reset));
    }

    /// No colour bypasses the decision: under each caps every colour the
    /// theme can produce lands in the caps' depth.
    #[test]
    fn every_theme_colour_goes_through_the_decision() {
        let (t, x, s, d) = (caps(TRUECOLOR), caps(XTERM256), caps(LINUX), caps(DUMB));
        for c in every_colour() {
            let ok_256 = !matches!(caps_color(x, c), Color::Rgb(..));
            let ok_16 = match caps_color(s, c) {
                Color::Rgb(..) => false,
                Color::Indexed(i) => i < 16,
                _ => true,
            };
            assert!(ok_256 && ok_16, "{c:?}");
            assert_eq!(caps_color(d, c), Color::Reset, "{c:?}");
            assert_eq!(caps_color(t, c), c, "truecolor passes {c:?} through");
        }
    }

    /// This crate's own escape strings (wordmark, welcome banner, the
    /// Guardian rows) follow the same decision.
    #[test]
    fn the_crate_strings_follow_the_decision() {
        for (vars, rgb, esc) in [
            (XTERM256, false, true),
            (TRUECOLOR, true, true),
            (DUMB, false, false),
        ] {
            let c = caps(vars);
            let mut out = crate::welcome_banner("0.1.0", c.mode());
            out.push_str(&crate::wordmark(c.mode()).join("\n"));
            for tick in 0..16 {
                out.push_str(&crate::bot_rows_with(tick, c.mode(), c.glyphs).join("\n"));
            }
            let truecolor = out.contains("38;2;") || out.contains("48;2;");
            assert_eq!(truecolor, rgb, "{vars:?}");
            assert_eq!(out.contains('\x1b'), esc, "{vars:?}");
            if !esc {
                assert!(out.is_ascii(), "{vars:?}: ASCII glyphs");
            }
        }
    }
}
