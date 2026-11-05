//! What the terminal can show, decided once: the colour depth, the glyph
//! set and whether it is a plain (`TERM=dumb`) terminal. Every colour GovRun
//! draws goes through [`TermCaps::paint`] (or the frame's [`ColorMode`] /
//! [`ColorDepth`] taken from the same caps), so no colour reaches the
//! terminal deeper than the terminal says it can show.
//!
//! The decision, in order:
//!
//! 1. `TERM=dumb`: [`TermCaps::plain`]. No colour, ASCII glyphs, and no
//!    alternate screen or mouse reporting.
//! 2. `NO_COLOR` (non-empty), colour switched off, or no VT escapes: no
//!    colour.
//! 3. `COLORTERM=truecolor` or `24bit`: 24-bit colour.
//! 4. A 16-colour `TERM` ([`sixteen_colors`]): the 16 system colours.
//! 5. Otherwise the xterm 256-colour palette, every RGB quantised with
//!    [`nearest256`].

use crate::{ColorDepth, ColorMode, GlyphSet, Rgb};

/// The 16 system colours as xterm draws them: index, then RGB.
pub const SYSTEM16: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (205, 0, 0),
    (0, 205, 0),
    (205, 205, 0),
    (0, 0, 238),
    (205, 0, 205),
    (0, 205, 205),
    (229, 229, 229),
    (127, 127, 127),
    (255, 0, 0),
    (0, 255, 0),
    (255, 255, 0),
    (92, 92, 255),
    (255, 0, 255),
    (0, 255, 255),
    (255, 255, 255),
];

/// The index (0–15) of the system colour nearest `rgb` by hue: greys go
/// to black, bright black, white or bright white by lightness; colours to
/// their hue's system colour, the bright one when light.
pub fn nearest16(rgb: (u8, u8, u8)) -> u8 {
    let (r, g, b) = (f32::from(rgb.0), f32::from(rgb.1), f32::from(rgb.2));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let v = max / 255.0;
    let sat = if max == 0.0 { 0.0 } else { (max - min) / max };
    // Very dark or grey: the grey ramp, whatever the tint.
    if sat < 0.25 || v < 0.2 {
        return match v {
            v if v < 0.25 => 0,
            v if v < 0.62 => 8,
            v if v < 0.85 => 7,
            _ => 15,
        };
    }
    let d = max - min;
    let hue = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let base = match hue {
        h if !(20.0..340.0).contains(&h) => 1,
        h if h < 70.0 => 3,
        h if h < 165.0 => 2,
        h if h < 200.0 => 6,
        h if h < 260.0 => 4,
        _ => 5,
    };
    if v > 0.8 { base + 8 } else { base }
}

/// The RGB of an xterm-256 index.
pub fn xterm256_rgb(idx: u8) -> (u8, u8, u8) {
    match idx {
        0..=15 => SYSTEM16[idx as usize],
        16..=231 => {
            let i = idx - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            (level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        _ => {
            let g = 8 + 10 * (idx - 232);
            (g, g, g)
        }
    }
}

/// The xterm-256 index (16–255: the 6x6x6 cube or the grey ramp) nearest
/// `rgb`. A colour that is already a cube or ramp colour maps to its own
/// index, so quantising twice changes nothing.
pub fn nearest256(rgb: Rgb) -> u8 {
    let (r, g, b) = rgb;
    if r == g && g == b && (8..=238).contains(&r) && (r - 8) % 10 == 0 {
        return 232 + (r - 8) / 10;
    }
    crate::to_256(rgb)
}

/// True when `v` is the `COLORTERM` value of a 24-bit terminal.
fn truecolor_value(v: &str) -> bool {
    let v = v.trim().to_ascii_lowercase();
    v == "truecolor" || v == "24bit"
}

/// True when the terminal reports 16 colours: colour is on, no
/// `COLORTERM` truecolor, and `TERM` names no 256-colour or direct-colour
/// variant (the Linux console, plain `xterm`, `vt100`, `screen`).
pub fn sixteen_colors(env: &dyn Fn(&str) -> Option<String>) -> bool {
    if env("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    if env("COLORTERM").is_some_and(|v| truecolor_value(&v)) {
        return false;
    }
    match env("TERM") {
        Some(t) if t == "dumb" || t.is_empty() => false,
        Some(t) => !(t.contains("256") || t.contains("direct") || t.contains("kitty")),
        None => false,
    }
}

/// One colour as the terminal will be told to draw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paint {
    /// The terminal's default colour: no escape at all.
    Default,
    /// An xterm palette index (0–15 in 16 colours, 16–255 in 256).
    Indexed(u8),
    /// 24-bit colour; only ever produced under [`ColorDepth::TrueColor`].
    Rgb(u8, u8, u8),
}

/// What the terminal can show, decided once from the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermCaps {
    /// The deepest colour the terminal shows; [`ColorDepth::Mono`] for none.
    pub depth: ColorDepth,
    /// The glyphs the Guardian (and any block art) may use.
    pub glyphs: GlyphSet,
    /// A plain terminal (`TERM=dumb`): no colour, ASCII, and no
    /// alternate screen and no mouse reporting. Full-screen panes read
    /// [`TermCaps::alternate_screen`] and [`TermCaps::mouse`].
    pub plain: bool,
}

impl TermCaps {
    /// A plain terminal: no colour escapes, ASCII glyphs, no alternate
    /// screen, no mouse reporting. What `TERM=dumb` gets.
    pub const fn plain() -> TermCaps {
        TermCaps {
            depth: ColorDepth::Mono,
            glyphs: GlyphSet::Ascii,
            plain: true,
        }
    }

    /// The caps for a terminal described by `env` lookups, where `color`
    /// says whether colour may be drawn at all (stdout is a terminal and
    /// it interprets VT escapes). See the module docs for the order.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>, color: bool) -> TermCaps {
        if env("TERM").is_some_and(|t| t.trim() == "dumb") {
            return TermCaps::plain();
        }
        let glyphs = GlyphSet::detect_from(env, true);
        let no_color = env("NO_COLOR").is_some_and(|v| !v.is_empty());
        let depth = if !color || no_color {
            ColorDepth::Mono
        } else if env("COLORTERM").is_some_and(|v| truecolor_value(&v)) {
            ColorDepth::TrueColor
        } else if sixteen_colors(env) {
            ColorDepth::Ansi16
        } else {
            ColorDepth::Ansi256
        };
        TermCaps {
            depth,
            glyphs,
            plain: false,
        }
    }

    /// The caps for this process: its environment, and colour only when
    /// stdout is a terminal that interprets VT escapes.
    pub fn detect() -> TermCaps {
        use std::io::IsTerminal as _;
        let vt = crate::ansi_supported();
        let mut caps = TermCaps::from_env(
            &|k| std::env::var(k).ok(),
            vt && std::io::stdout().is_terminal(),
        );
        if !vt {
            caps.glyphs = GlyphSet::Ascii;
        }
        caps
    }

    /// True when any colour is drawn.
    pub fn color(self) -> bool {
        self.depth != ColorDepth::Mono
    }

    /// True when a full-screen pane may switch to the alternate screen.
    pub fn alternate_screen(self) -> bool {
        !self.plain
    }

    /// True when a full-screen pane may turn on mouse reporting.
    pub fn mouse(self) -> bool {
        !self.plain
    }

    /// The frame colour mode for these caps. 16 colours draw frames in
    /// 256 and map them afterwards (or use [`TermCaps::depth`] directly
    /// with [`crate::render`], which fits cells to the 16 colours).
    pub fn mode(self) -> ColorMode {
        match self.depth {
            ColorDepth::TrueColor => ColorMode::TrueColor,
            ColorDepth::Ansi256 | ColorDepth::Ansi16 => ColorMode::Ansi256,
            ColorDepth::Mono => ColorMode::None,
        }
    }

    /// `rgb` as these caps draw it: as is in 24-bit colour, the nearest
    /// 256-colour index, the nearest system colour, or nothing.
    pub fn paint(self, rgb: Rgb) -> Paint {
        match self.depth {
            ColorDepth::TrueColor => Paint::Rgb(rgb.0, rgb.1, rgb.2),
            ColorDepth::Ansi256 => Paint::Indexed(nearest256(rgb)),
            ColorDepth::Ansi16 => Paint::Indexed(nearest16(rgb)),
            ColorDepth::Mono => Paint::Default,
        }
    }

    /// An xterm palette index as these caps draw it: indexes above 15 go
    /// to the nearest system colour in 16 colours, and nothing is drawn
    /// without colour.
    pub fn paint_indexed(self, idx: u8) -> Paint {
        match self.depth {
            ColorDepth::Mono => Paint::Default,
            ColorDepth::Ansi16 if idx > 15 => Paint::Indexed(nearest16(xterm256_rgb(idx))),
            _ => Paint::Indexed(idx),
        }
    }

    /// The SGR escape that sets the foreground (or, with `background`,
    /// the background) to `rgb`; empty without colour.
    pub fn sgr(self, rgb: Rgb, background: bool) -> String {
        match self.paint(rgb) {
            Paint::Default => String::new(),
            Paint::Indexed(i) if i < 16 => {
                let base = if background { 40 } else { 30 };
                let code = if i < 8 { base + i } else { base + 60 + i - 8 };
                format!("\x1b[{code}m")
            }
            Paint::Indexed(i) => format!("\x1b[{};5;{i}m", if background { 48 } else { 38 }),
            Paint::Rgb(r, g, b) => {
                format!("\x1b[{};2;{r};{g};{b}m", if background { 48 } else { 38 })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Mood, Scale};

    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    fn caps(vars: &'static [(&'static str, &'static str)]) -> TermCaps {
        TermCaps::from_env(&env(vars), true)
    }

    const XTERM256: &[(&str, &str)] = &[("TERM", "xterm-256color")];
    const TRUECOLOR: &[(&str, &str)] = &[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];
    const DUMB: &[(&str, &str)] = &[("TERM", "dumb"), ("COLORTERM", "truecolor")];

    #[test]
    fn the_decision_follows_the_environment() {
        assert_eq!(caps(XTERM256).depth, ColorDepth::Ansi256);
        assert_eq!(caps(TRUECOLOR).depth, ColorDepth::TrueColor);
        assert_eq!(
            caps(&[("TERM", "xterm"), ("COLORTERM", "24bit")]).depth,
            ColorDepth::TrueColor
        );
        assert_eq!(caps(&[("TERM", "linux")]).depth, ColorDepth::Ansi16);
        assert_eq!(caps(&[("TERM", "linux")]).glyphs, GlyphSet::HalfBlocks);
        assert_eq!(
            caps(&[("TERM", "xterm-256color"), ("NO_COLOR", "1")]).depth,
            ColorDepth::Mono
        );
        assert_eq!(
            TermCaps::from_env(&env(TRUECOLOR), false).depth,
            ColorDepth::Mono
        );
        assert_eq!(caps(DUMB), TermCaps::plain());
        assert!(!caps(XTERM256).plain && caps(XTERM256).alternate_screen());
    }

    #[test]
    fn a_dumb_terminal_is_plain_no_colour_no_alternate_screen_no_mouse() {
        let c = caps(DUMB);
        assert!(c.plain && !c.color() && !c.alternate_screen() && !c.mouse());
        assert_eq!(c.glyphs, GlyphSet::Ascii);
        assert_eq!(c.mode(), ColorMode::None);
        assert_eq!(c.paint((0x5e, 0xad, 0xb8)), Paint::Default);
        assert_eq!(c.sgr((0x5e, 0xad, 0xb8), false), "");
    }

    #[test]
    fn nearest256_keeps_the_accent_hue_and_is_idempotent() {
        assert_eq!(nearest256((0x5e, 0xad, 0xb8)), 73, "accent teal");
        for i in 16..=255u8 {
            assert_eq!(nearest256(xterm256_rgb(i)), i, "index {i}");
        }
    }

    /// Every RGB on a 5-step lattice (and every index) under each caps:
    /// 24-bit only with truecolor, indexes 16+ only in 256, nothing dumb.
    #[test]
    fn every_colour_goes_through_the_decision() {
        let lattice = (0..=255u8)
            .step_by(5)
            .flat_map(|r| (0..=255u8).step_by(5).map(move |g| (r, g)))
            .flat_map(|(r, g)| (0..=255u8).step_by(5).map(move |b| (r, g, b)));
        let [t, x, s, d] = [
            caps(TRUECOLOR),
            caps(XTERM256),
            caps(&[("TERM", "linux")]),
            caps(DUMB),
        ];
        for rgb in lattice {
            assert!(matches!(t.paint(rgb), Paint::Rgb(..)));
            assert!(
                matches!(x.paint(rgb), Paint::Indexed(i) if i >= 16),
                "{rgb:?}"
            );
            assert!(
                matches!(s.paint(rgb), Paint::Indexed(i) if i < 16),
                "{rgb:?}"
            );
            assert_eq!(d.paint(rgb), Paint::Default);
            assert!(!x.sgr(rgb, false).contains(";2;") && x.sgr(rgb, true).contains("48;5;"));
            assert!(!s.sgr(rgb, true).contains(";5;"));
        }
        for i in 0..=255u8 {
            assert!(matches!(s.paint_indexed(i), Paint::Indexed(j) if j < 16));
            assert_eq!(d.paint_indexed(i), Paint::Default);
        }
    }

    /// The Guardian's cells, rendered at the caps' depth and glyph set:
    /// only 256-palette colours in 256, free RGB in truecolor, bare ASCII
    /// with no colour on a dumb terminal.
    #[test]
    fn the_mascot_cells_follow_the_decision() {
        let moods = [Mood::Idle, Mood::Working, Mood::Alert, Mood::Happy];
        let mut off_palette_true = 0usize;
        for scale in [Scale::Welcome, Scale::Compact, Scale::Large] {
            for mood in moods {
                for tick in 0..16 {
                    let x = caps(XTERM256);
                    for c in crate::render_with(mood, tick, x.depth, scale, x.glyphs)
                        .iter()
                        .flatten()
                    {
                        for rgb in c.fg.into_iter().chain(c.bg) {
                            assert_eq!(xterm256_rgb(nearest256(rgb)), rgb, "{rgb:?}");
                        }
                    }
                    let rows = crate::cells_to_rows(
                        &crate::render_with(mood, tick, x.depth, scale, x.glyphs),
                        x.depth,
                    );
                    assert!(rows.iter().all(|r| !r.contains(";2;")));
                    let t = caps(TRUECOLOR);
                    for c in crate::render_with(mood, tick, t.depth, scale, t.glyphs)
                        .iter()
                        .flatten()
                    {
                        off_palette_true +=
                            c.fg.into_iter()
                                .filter(|&rgb| xterm256_rgb(nearest256(rgb)) != rgb)
                                .count();
                    }
                    let d = caps(DUMB);
                    for c in crate::render_with(mood, tick, d.depth, scale, d.glyphs)
                        .iter()
                        .flatten()
                    {
                        assert!(c.fg.is_none() && c.bg.is_none() && c.glyph.is_ascii());
                    }
                    for mode in [x.mode(), d.mode()] {
                        let f = crate::frame(mood, tick, mode).rows.join("");
                        assert!(!f.contains(";2;"));
                        if mode == ColorMode::None {
                            assert!(!f.contains('\x1b') && f.is_ascii());
                        }
                    }
                }
            }
        }
        assert!(off_palette_true > 0, "truecolor keeps the blended RGB");
    }
}
