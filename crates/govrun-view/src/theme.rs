//! The view's colours: the roles of `govrun_tui::theme`, each
//! with its 256-colour fallback, carried into the terminal. Truecolor
//! where the terminal has it, the nearest xterm-256 index otherwise, and
//! no colour at all under `NO_COLOR`.
//!
//! Three text tones (text, secondary, muted); three state colours: allow
//! (allowed calls), ask (what waits for a person), block (denials and
//! failures); one accent, the header's `◆`. Everything else, engine names
//! and headings included, is a tone. Under the light theme every role
//! takes its light value ([`Palette::c`]). Nothing here is pink or purple.

use govrun_core::{EngineId, Severity};
use ratatui::style::{Color, Modifier, Style};

/// How many colours the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// 24-bit colour (`COLORTERM=truecolor` or `24bit`).
    True,
    /// The xterm 256-colour palette.
    Ansi256,
    /// The 16 system colours: each theme colour mapped to the nearest.
    Ansi16,
    /// No colour (`NO_COLOR`, or colour switched off).
    None,
}

impl Depth {
    /// The depth for `color` (from `color_enabled()`) and the environment.
    pub fn detect(color: bool) -> Depth {
        let depth = Depth::from_env(color, std::env::var("COLORTERM").ok().as_deref());
        if depth == Depth::Ansi256 && govrun_tui::sixteen_colors(&|k| std::env::var(k).ok()) {
            Depth::Ansi16
        } else {
            depth
        }
    }

    /// The depth given whether colour is on and the `COLORTERM` value.
    pub fn from_env(color: bool, colorterm: Option<&str>) -> Depth {
        if !color {
            return Depth::None;
        }
        match colorterm.map(|s| s.to_ascii_lowercase()) {
            Some(s) if s == "truecolor" || s == "24bit" => Depth::True,
            _ => Depth::Ansi256,
        }
    }
}

/// A theme colour: its truecolor value and its 256-colour fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tone {
    pub rgb: (u8, u8, u8),
    pub idx: u8,
}

const fn tone(r: u8, g: u8, b: u8, idx: u8) -> Tone {
    Tone {
        rgb: (r, g, b),
        idx,
    }
}

/// A shared role's dark value with its 256-colour index.
const fn role(r: govrun_tui::theme::Role, idx: u8) -> Tone {
    Tone { rgb: r.dark, idx }
}

use govrun_tui::theme as roles;

// The app's tokens (styles.css :root, dark theme).
pub const BG_SECONDARY: Tone = role(roles::ON_STATE_ROLE, 233);
/// Overlays, the form and lists only: the terminal's own background is
/// never painted.
pub const BG_CARD: Tone = role(roles::CARD_ROLE, 233);
pub const BG_ELEVATED: Tone = tone(0x1a, 0x20, 0x29, 235);
/// The selected row's band.
/// Neutral: colour means security state only.
pub const BG_SELECTED: Tone = role(roles::SELECTED_ROLE, 234);
/// Inactive tile borders and separators.
pub const BORDER: Tone = role(roles::BORDER_ROLE, 235);
pub const BORDER_LIGHT: Tone = tone(0x30, 0x38, 0x44, 238);
pub const TEXT: Tone = role(roles::TEXT_ROLE, 255);
/// Labels, model names, counts, spend and engine names.
pub const TEXT_SECONDARY: Tone = role(roles::SECONDARY_ROLE, 250);
/// Hints, timestamps and footers only.
pub const TEXT_MUTED: Tone = role(roles::MUTED_ROLE, 102);
/// The one accent: the header's `◆` alone, a cool steel blue
/// told apart from the text tone.
pub const ACCENT: Tone = role(roles::ACCENT_ROLE, 153);
/// The focused tile's border, and nothing else: the text tone (the
/// accent is the header's `◆` alone).
pub const BORDER_FOCUS: Tone = TEXT;
pub const ACCENT_SECONDARY: Tone = tone(0xc9, 0xd1, 0xdb, 252);
pub const SUCCESS: Tone = role(roles::ALLOW_ROLE, 36);
pub const WARNING: Tone = role(roles::ASK_ROLE, 214);
pub const DANGER: Tone = role(roles::BLOCK_ROLE, 203);
pub const INFO: Tone = tone(0x3b, 0x82, 0xf6, 69);
pub const SEV_CRITICAL: Tone = DANGER;
pub const SEV_HIGH: Tone = tone(0xf9, 0x73, 0x16, 208);
pub const SEV_MEDIUM: Tone = WARNING;
pub const SEV_LOW: Tone = tone(0x60, 0xa5, 0xfa, 75);
/// Spend and cost figures: kept, no longer drawn (spend is
/// [`TEXT_SECONDARY`]).
pub const SPEND: Tone = tone(0xa3, 0xe6, 0x35, 149);

// Engine identity colours (no pink, no purple): kept, no longer drawn
// (engine names are [`TEXT_SECONDARY`]).
/// claude-code: a copper, warm but neither the amber of `waiting` nor pink.
pub const ENGINE_CLAUDE: Tone = tone(0xc2, 0x6d, 0x3c, 166);
pub const ENGINE_CODEX: Tone = tone(0x10, 0xa3, 0x7f, 36);
pub const ENGINE_GEMINI: Tone = tone(0x42, 0x85, 0xf4, 69);
pub const ENGINE_OPENCODE: Tone = tone(0x2d, 0xd4, 0xbf, 80);

/// The 256-colour index of each role's light value.
const LIGHT_IDX: [(Tone, u8); 13] = [
    (TEXT, 235),
    (TEXT_SECONDARY, 238),
    (TEXT_MUTED, 243),
    (ACCENT, 24),
    (SUCCESS, 29),
    (WARNING, 130),
    (DANGER, 160),
    (BORDER, 252),
    (BORDER_LIGHT, 250),
    (BG_CARD, 255),
    (BG_SECONDARY, 231),
    (BG_SELECTED, 254),
    (BG_ELEVATED, 254),
];

/// The light-theme values of the view's own greys (not shared roles).
const LIGHT_VIEW: [(Tone, (u8, u8, u8)); 2] = [
    (BORDER_LIGHT, (0xb9, 0xc1, 0xcb)),
    (BG_ELEVATED, (0xec, 0xef, 0xf3)),
];

/// `t` under the light theme: a role's light value and index; a tone with
/// no light value (the kept, undrawn identity colours) is left.
pub fn light_tone(t: Tone) -> Tone {
    let rgb = govrun_tui::theme::light_rgb(t.rgb)
        .or_else(|| LIGHT_VIEW.iter().find(|(v, _)| *v == t).map(|(_, l)| *l));
    let idx = LIGHT_IDX.iter().find(|(v, _)| *v == t).map(|(_, i)| *i);
    match (rgb, idx) {
        (Some(rgb), Some(idx)) => Tone { rgb, idx },
        (Some(rgb), None) => Tone {
            rgb,
            idx: govrun_tui::nearest256(rgb),
        },
        _ => t,
    }
}

/// The theme, bound to a colour depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub depth: Depth,
    /// The light theme's values (`[ui] theme`).
    pub light: bool,
}

impl Palette {
    /// The palette at `depth` in this process's theme.
    pub fn new(depth: Depth) -> Palette {
        Palette {
            depth,
            light: govrun_tui::theme::light(),
        }
    }

    /// The palette at `depth` in the theme `light` names.
    pub fn themed(depth: Depth, light: bool) -> Palette {
        Palette { depth, light }
    }

    /// True when any colour is drawn.
    pub fn color(self) -> bool {
        self.depth != Depth::None
    }

    /// The text of a chip: padded with spaces when colour draws its
    /// background, bracketed as `[ text ]` when there is no colour.
    pub fn chip(self, text: &str) -> String {
        match self.depth {
            Depth::None => format!("[ {text} ]"),
            _ => format!(" {text} "),
        }
    }

    /// The tag on a call the decision model scored or answered: `d` in
    /// the amber role, `[d]` where there is no colour.
    pub fn decision_tag(self) -> (&'static str, Style) {
        let role = govrun_tui::theme::AMBER_ROLE;
        let rgb = if self.light { role.light } else { role.dark };
        let style = match self.raw(rgb) {
            Some(c) => Style::default().fg(c),
            None => Style::default(),
        };
        (govrun_tui::theme::decision_tag(self.color()), style)
    }

    /// The mascot's colour mode for this depth.
    pub fn mascot_mode(self) -> govrun_mascot::ColorMode {
        match self.depth {
            Depth::True => govrun_mascot::ColorMode::TrueColor,
            // The 16-colour pass maps the bot's indexes after drawing.
            Depth::Ansi256 | Depth::Ansi16 => govrun_mascot::ColorMode::Ansi256,
            Depth::None => govrun_mascot::ColorMode::None,
        }
    }

    fn c(self, t: Tone) -> Option<Color> {
        let t = if self.light { light_tone(t) } else { t };
        match self.depth {
            Depth::True => Some(Color::Rgb(t.rgb.0, t.rgb.1, t.rgb.2)),
            Depth::Ansi256 => Some(Color::Indexed(t.idx)),
            // The border and selection greys are near black: the nearest
            // system colour would be black itself and vanish on a black
            // terminal, so they take bright black.
            Depth::Ansi16
                if !self.light && (t == BORDER || t == BORDER_LIGHT || t == BG_SELECTED) =>
            {
                Some(govrun_tui::theme::SYSTEM_BRIGHT_BLACK)
            }
            Depth::Ansi16 => Some(Color::Indexed(govrun_tui::nearest16(t.rgb))),
            Depth::None => None,
        }
    }

    /// A colour given as its own `rgb` (the guardian's shell, visor and
    /// eyes) at this depth: true colour as is, else the nearest indexed
    /// colour, `None` without colour.
    pub fn raw(self, rgb: (u8, u8, u8)) -> Option<Color> {
        match self.depth {
            Depth::True => Some(Color::Rgb(rgb.0, rgb.1, rgb.2)),
            Depth::Ansi256 => Some(Color::Indexed(govrun_tui::nearest256(rgb))),
            Depth::Ansi16 => Some(Color::Indexed(govrun_tui::nearest16(rgb))),
            Depth::None => None,
        }
    }

    /// Foreground `t`.
    pub fn fg(self, t: Tone) -> Style {
        match self.c(t) {
            Some(c) => Style::default().fg(c),
            None => Style::default(),
        }
    }

    /// Background `t`.
    pub fn bg(self, t: Tone) -> Style {
        match self.c(t) {
            Some(c) => Style::default().bg(c),
            None => Style::default(),
        }
    }

    /// Foreground `f` on background `b`.
    pub fn on(self, f: Tone, b: Tone) -> Style {
        self.fg(f).patch(self.bg(b))
    }

    /// A word in colour `t`, as plain text: no background, no bold (a
    /// filled pill is only for `waiting for you`, [`Palette::pill_filled`]).
    pub fn pill(self, t: Tone) -> Style {
        self.fg(t)
    }

    /// A filled pill: dark text on a `t` background (uppercase action
    /// words such as ALLOW and BLOCK).
    pub fn pill_filled(self, t: Tone) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::BOLD),
            _ => self.on(BG_SECONDARY, t).add_modifier(Modifier::BOLD),
        }
    }

    pub fn text(self) -> Style {
        self.fg(TEXT)
    }
    pub fn secondary(self) -> Style {
        self.fg(TEXT_SECONDARY)
    }
    /// Hints, separators, footers. A colour, never the dim attribute
    /// (plain text when there is no colour).
    pub fn muted(self) -> Style {
        self.fg(TEXT_MUTED)
    }
    /// What was the accent (a key, a heading, the selection marker): the
    /// text tone; the accent itself is [`Palette::brand`].
    pub fn accent(self) -> Style {
        self.fg(TEXT)
    }
    /// The brand mark, the header's `◆`: the one accent on a screen.
    pub fn brand(self) -> Style {
        self.fg(ACCENT)
    }
    /// Inactive tile borders and separators.
    pub fn border(self) -> Style {
        self.fg(BORDER)
    }
    /// The focused tile's border: the one focus signal (bold without
    /// colour, the only way it differs from the others there).
    pub fn border_focus(self) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::BOLD),
            _ => self.fg(BORDER_FOCUS),
        }
    }
    /// A heading (a section title, the column's name): the accent, bold.
    pub fn heading(self) -> Style {
        self.accent().add_modifier(Modifier::BOLD)
    }
    /// An allowed call: the allow colour.
    pub fn allow(self) -> Style {
        self.fg(SUCCESS)
    }
    /// A denied call or a failure: the block colour, bold.
    pub fn deny(self) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::BOLD),
            _ => self.fg(DANGER).add_modifier(Modifier::BOLD),
        }
    }
    pub fn ask(self) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::BOLD),
            _ => self.fg(WARNING),
        }
    }
    /// Neutral information (a task running elsewhere, a quiet time): grey,
    /// the budget keeps blue for nothing.
    pub fn info(self) -> Style {
        self.secondary()
    }
    /// Spend: grey, like any other number.
    pub fn spend(self) -> Style {
        self.secondary()
    }
    /// An engine's name: secondary text, like any other label.
    pub fn engine_name(self) -> Style {
        self.secondary()
    }
    /// `s` underlined, the underline in the accent on truecolor terminals.
    /// A coloured underline (SGR 58) is left out at 256 colours: terminals
    /// without it, such as Apple Terminal, read its parameters as blink or
    /// a foreground colour.
    pub fn underlined_accent(self, s: Style) -> Style {
        let s = s.add_modifier(Modifier::UNDERLINED);
        match self.depth {
            Depth::True => match self.c(TEXT) {
                Some(c) => s.underline_color(c),
                None => s,
            },
            _ => s,
        }
    }
    /// A key name in a hint line: the accent, bold.
    pub fn key(self) -> Style {
        self.accent().add_modifier(Modifier::BOLD)
    }
    pub fn warning(self) -> Style {
        self.fg(WARNING)
    }
    /// A good state (active, connected, enforced): the text tone (colour
    /// is for the allow, ask and block states only).
    pub fn success(self) -> Style {
        self.text()
    }

    pub fn severity_tone(s: Severity) -> Tone {
        match s {
            Severity::Low => SEV_LOW,
            Severity::Medium => SEV_MEDIUM,
            Severity::High => SEV_HIGH,
            Severity::Critical => SEV_CRITICAL,
        }
    }

    pub fn severity(self, s: Severity) -> Style {
        match self.depth {
            Depth::None => match s {
                Severity::Low => Style::default(),
                Severity::Medium => Style::default(),
                Severity::High => Style::default().add_modifier(Modifier::BOLD),
                Severity::Critical => {
                    Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                }
            },
            // Low reads grey; anything above asks for a look.
            _ => match s {
                Severity::Low => self.muted(),
                Severity::Medium | Severity::High => self.warning(),
                Severity::Critical => self.warning().add_modifier(Modifier::BOLD),
            },
        }
    }

    pub fn engine_tone(e: EngineId) -> Tone {
        match e {
            EngineId::ClaudeCode => ENGINE_CLAUDE,
            EngineId::Codex => ENGINE_CODEX,
            EngineId::Gemini => ENGINE_GEMINI,
            EngineId::OpenCode => ENGINE_OPENCODE,
            // govrun's native harness wears the app accent.
            EngineId::Native => ACCENT,
        }
    }

    /// An engine's name or glyph: grey, whatever the engine (its glyph's
    /// shape tells it apart); [`Palette::engine_tone`] stays for callers
    /// that want the identity tone itself.
    pub fn engine(self, _e: EngineId) -> Style {
        self.secondary()
    }

    /// The header's base: the terminal's own background, secondary text
    /// (only the product name is bold).
    pub fn header_bar(self) -> Style {
        self.secondary()
    }

    /// The table header row.
    pub fn table_head(self) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::UNDERLINED),
            _ => self.secondary(),
        }
    }

    /// A card's background (rail cards, the governance block).
    pub fn card(self) -> Style {
        self.bg(BG_CARD)
    }

    /// What the pointer is over (a rail card, a tab, a footer chip): the
    /// selected card's background, text colours unchanged; reverse video
    /// without colour.
    pub fn hover(self) -> Style {
        match self.depth {
            // Without colour, bold: never a reverse-video block.
            Depth::None => Style::default().add_modifier(Modifier::BOLD),
            _ => self.bg(BG_SELECTED),
        }
    }

    /// A pane border under the pointer: [`Palette::border`], since the
    /// focused tile's border is the one focus signal.
    pub fn border_hover(self) -> Style {
        self.border()
    }

    /// The selected rail card's background.
    pub fn selected_card(self) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::BOLD),
            _ => self.bg(BG_SELECTED),
        }
    }
}

/// The glyph shown before an engine's name (one ASCII character each in
/// an ASCII terminal).
pub fn engine_glyph(e: EngineId) -> &'static str {
    match e {
        EngineId::ClaudeCode => govrun_tui::glyph("✦", "*"),
        EngineId::Codex => govrun_tui::glyph("◈", "#"),
        EngineId::Gemini => govrun_tui::glyph("◆", "+"),
        EngineId::OpenCode => govrun_tui::glyph("▣", "="),
        EngineId::Native => govrun_tui::glyph("◉", "@"),
    }
}

/// Where the Guardian mascot may appear in an agent's pane: only in the
/// native harness's stage tab and empty pane (it lands in phase 2). The
/// home screen shows the bot too (see `render`). `Some`
/// gives the mood the slot starts in.
pub fn mascot_slot_for(engine: EngineId) -> Option<govrun_mascot::Mood> {
    match engine {
        EngineId::Native => Some(govrun_mascot::Mood::Idle),
        EngineId::ClaudeCode | EngineId::Codex | EngineId::Gemini | EngineId::OpenCode => None,
    }
}

/// The harness label the app uses for an engine.
pub fn engine_label(e: EngineId) -> &'static str {
    govrun_tui::engine_name(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn depth_follows_colorterm_and_no_color() {
        assert_eq!(Depth::from_env(true, Some("truecolor")), Depth::True);
        assert_eq!(Depth::from_env(true, Some("24bit")), Depth::True);
        assert_eq!(Depth::from_env(true, None), Depth::Ansi256);
        assert_eq!(Depth::from_env(true, Some("yes")), Depth::Ansi256);
        assert_eq!(Depth::from_env(false, Some("truecolor")), Depth::None);
    }

    #[test]
    fn engines_map_to_their_colours_and_none_is_pink_or_purple() {
        let p = Palette::new(Depth::True);
        assert_eq!(
            p.fg(Palette::engine_tone(EngineId::ClaudeCode)).fg,
            Some(Color::Rgb(0xc2, 0x6d, 0x3c))
        );
        // claude-code's copper never competes with the amber `waiting`
        // state: a clearly lower green, and another 256-colour index.
        assert!(ENGINE_CLAUDE.rgb.1 + 40 < WARNING.rgb.1);
        assert_ne!(ENGINE_CLAUDE.idx, WARNING.idx);
        assert_ne!(ENGINE_CLAUDE.idx, SEV_HIGH.idx);
        assert_eq!(
            p.fg(Palette::engine_tone(EngineId::Codex)).fg,
            Some(Color::Rgb(0x10, 0xa3, 0x7f))
        );
        assert_eq!(
            p.fg(Palette::engine_tone(EngineId::Gemini)).fg,
            Some(Color::Rgb(0x42, 0x85, 0xf4))
        );
        assert_eq!(
            p.fg(Palette::engine_tone(EngineId::OpenCode)).fg,
            Some(Color::Rgb(0x2d, 0xd4, 0xbf))
        );
        // Pink and purple both have red and blue well above green.
        for t in [
            BG_SECONDARY,
            BG_CARD,
            BG_ELEVATED,
            BG_SELECTED,
            BORDER,
            BORDER_LIGHT,
            TEXT,
            TEXT_SECONDARY,
            TEXT_MUTED,
            ACCENT,
            ACCENT_SECONDARY,
            SUCCESS,
            WARNING,
            DANGER,
            INFO,
            SEV_HIGH,
            SEV_LOW,
            SPEND,
            ENGINE_CLAUDE,
            ENGINE_CODEX,
            ENGINE_GEMINI,
            ENGINE_OPENCODE,
        ] {
            let (r, g, b) = t.rgb;
            let pinkish =
                r > 150 && b > 120 && g < r.saturating_sub(40) && g < b.saturating_sub(20);
            assert!(!pinkish, "{t:?} reads as pink or purple");
        }
    }

    #[test]
    fn ansi256_uses_indices_and_none_uses_nothing() {
        let p = Palette::new(Depth::Ansi256);
        assert_eq!(p.accent().fg, Some(Color::Indexed(255)));
        assert_eq!(p.selected_card().bg, Some(Color::Indexed(234)));
        assert_eq!(p.chip("x"), " x ");
        assert_eq!(Palette::new(Depth::None).chip("x"), "[ x ]");
        assert!(
            !Palette::new(Depth::None)
                .pill_filled(ACCENT)
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert_eq!(
            p.deny().fg,
            Some(Color::Indexed(203)),
            "deny wears the block colour"
        );
        let off = Palette::new(Depth::None);
        assert_eq!(off.accent().fg, None);
        assert_eq!(off.header_bar().bg, None);
        assert_eq!(off.engine(EngineId::Codex).fg, None);
        assert!(!off.color());
    }

    #[test]
    fn the_colour_budget_keeps_structure_grey() {
        let p = Palette::new(Depth::True);
        let grey = |c: Option<Color>| match c {
            Some(Color::Rgb(r, g, b)) => r.abs_diff(g) < 30 && g.abs_diff(b) < 30,
            _ => false,
        };
        assert!(grey(p.spend().fg), "spend is grey");
        assert!(grey(p.info().fg), "neutral info is grey");
        assert!(grey(p.engine_name().fg), "engine names are grey");
        assert_eq!(p.key().fg, p.accent().fg, "key names wear the accent");
        assert!(p.key().add_modifier.contains(Modifier::BOLD));
        assert!(grey(p.muted().fg) && grey(p.secondary().fg) && grey(p.text().fg));
        // The accent is near-white chrome now; colour is kept for
        // security state (warning, danger, success, severities).
        assert!(grey(p.accent().fg), "the accent is near-white");
        assert!(!grey(p.fg(WARNING).fg) && !grey(p.fg(DANGER).fg));
        let u = Palette::new(Depth::Ansi256).underlined_accent(Style::default());
        assert!(u.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(u.underline_color, None, "no SGR 58 at 256 colours");
        assert!(
            p.underlined_accent(Style::default())
                .underline_color
                .is_some()
        );
        // Allow, ask and block each wear their state colour.
        assert_eq!(p.allow().fg, p.fg(SUCCESS).fg);
        assert!(!grey(p.allow().fg) && !grey(p.deny().fg) && !grey(p.ask().fg));
    }

    #[test]
    fn glyphs_are_one_column_wide() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for e in [
            EngineId::ClaudeCode,
            EngineId::Codex,
            EngineId::Gemini,
            EngineId::OpenCode,
        ] {
            assert_eq!(engine_glyph(e).width(), 1, "{e:?}");
        }
    }

    #[test]
    fn the_native_harness_wears_the_accent() {
        let p = Palette::new(Depth::True);
        assert_eq!(
            p.fg(Palette::engine_tone(EngineId::Native)).fg,
            p.brand().fg
        );
        assert_eq!(engine_label(EngineId::Native), "GovRun harness");
    }

    #[test]
    fn one_accent_and_the_three_state_colours_are_the_only_hues() {
        let p = Palette::new(Depth::True);
        let accent = p.accent().fg;
        let warning = p.warning().fg;
        let grey = |c: Option<Color>| match c {
            Some(Color::Rgb(r, g, b)) => r.abs_diff(g) < 30 && g.abs_diff(b) < 30,
            _ => false,
        };
        // Allowed in the allow colour, a good state in the text
        // tone (what was the accent), asks in the ask colour, denials in
        // the block colour.
        assert_eq!(p.allow().fg, p.fg(SUCCESS).fg);
        assert_eq!(p.success().fg, accent);
        assert_eq!(p.ask().fg, warning);
        assert_eq!(p.deny().fg, p.fg(DANGER).fg);
        for s in [Severity::Medium, Severity::High, Severity::Critical] {
            assert_eq!(p.severity(s).fg, warning, "{s:?}");
        }
        assert!(grey(p.severity(Severity::Low).fg));
        // Engines: grey, every one.
        for e in [
            EngineId::ClaudeCode,
            EngineId::Codex,
            EngineId::Gemini,
            EngineId::OpenCode,
            EngineId::Native,
        ] {
            assert!(grey(p.engine(e).fg), "{e:?}");
        }
    }

    #[test]
    fn only_the_native_harness_has_a_mascot_slot() {
        assert!(mascot_slot_for(EngineId::Native).is_some());
        for e in [
            EngineId::ClaudeCode,
            EngineId::Codex,
            EngineId::Gemini,
            EngineId::OpenCode,
        ] {
            assert!(mascot_slot_for(e).is_none(), "{e:?}");
        }
    }

    #[test]
    fn sixteen_colours_map_every_tone_to_a_system_colour() {
        let p = Palette::new(Depth::Ansi16);
        for t in [
            TEXT, TEXT_MUTED, ACCENT, SUCCESS, WARNING, DANGER, BG_CARD, SPEND,
        ] {
            match p.fg(t).fg {
                Some(Color::Indexed(i)) => assert!(i < 16, "{t:?} → {i}"),
                other => panic!("{t:?}: {other:?}"),
            }
        }
        assert_eq!(p.fg(DANGER).fg, Some(Color::Indexed(9)));
        assert_eq!(p.fg(ACCENT).fg, Some(Color::Indexed(15)));
        // The near-black greys stay visible: bright black, never black.
        assert_eq!(p.border().fg, Some(Color::Indexed(8)));
        assert_eq!(p.fg(BORDER_LIGHT).fg, Some(Color::Indexed(8)));
        assert_eq!(p.selected_card().bg, Some(Color::Indexed(8)));
        // NO_COLOR: nothing painted at all.
        assert_eq!(Palette::new(Depth::None).fg(DANGER), Style::default());
    }

    #[test]
    fn the_light_palette_swaps_every_drawn_role() {
        let dark = Palette::themed(Depth::True, false);
        let light = Palette::themed(Depth::True, true);
        for t in [
            TEXT,
            TEXT_SECONDARY,
            TEXT_MUTED,
            ACCENT,
            SUCCESS,
            WARNING,
            DANGER,
            BORDER,
            BORDER_LIGHT,
            BG_CARD,
            BG_SELECTED,
            BG_SECONDARY,
            BG_ELEVATED,
        ] {
            assert_ne!(dark.fg(t).fg, light.fg(t).fg, "{t:?}");
            let lt = light_tone(t);
            assert_ne!(lt.idx, t.idx, "{t:?} keeps its 256 index");
        }
        // The light text is dark: low luminance against a light terminal.
        let l = light_tone(TEXT).rgb;
        assert!(govrun_tui::theme::luminance(l) < 60.0, "{l:?}");
        assert_eq!(
            light.text().fg,
            Some(Color::Rgb(l.0, l.1, l.2)),
            "the text tone"
        );
        // At 256 colours the light index is used.
        let p = Palette::themed(Depth::Ansi256, true);
        assert_eq!(p.text().fg, Some(Color::Indexed(235)));
    }
}
