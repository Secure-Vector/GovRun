//! The harness's welcome block: the Guardian beside the GOVRUN wordmark,
//! `harness by SecureVector` directly under the letters, then the model
//! line and the command list, aligned to the wordmark's left edge. No
//! border and no title: the block is the first thing under the header bar.

use govrun_mascot::{ColorMode, Scale};
use unicode_width::UnicodeWidthStr;

/// Columns between the mascot and the wordmark.
pub const WELCOME_GAP: usize = 2;
/// The command column's width in the command list.
pub const COMMAND_COLS: usize = 9;

/// Terminal columns from which the welcome draws the large Guardian.
pub const LARGE_MIN_COLS: usize = 100;
/// Terminal rows from which the welcome draws the large Guardian.
pub const LARGE_MIN_ROWS: usize = 30;

/// The Guardian's scale on the welcome screens for a terminal of `cols`
/// by `rows`: [`Scale::Large`] from [`LARGE_MIN_COLS`] by
/// [`LARGE_MIN_ROWS`], [`Scale::Welcome`] below that; never
/// [`Scale::Compact`].
pub fn welcome_scale(cols: usize, rows: usize) -> Scale {
    if cols >= LARGE_MIN_COLS && rows >= LARGE_MIN_ROWS {
        Scale::Large
    } else {
        Scale::Welcome
    }
}

/// [`welcome_scale`] for this process's terminal (stdout, else `COLUMNS`
/// and `LINES`); [`Scale::Welcome`] when the size is unknown.
pub fn ambient_scale() -> Scale {
    govrun_mascot::terminal_size().map_or(Scale::Welcome, |(c, r)| {
        welcome_scale(usize::from(c), usize::from(r))
    })
}

/// The muted grey of labels and hints (the app's `--text-muted`).
pub(crate) const MUTED_RGB: (u8, u8, u8) = crate::theme::MUTED_ROLE.dark;
/// The accent: near-white chrome (the app's `--accent`); colour means
/// security state only.
pub(crate) const ACCENT_RGB: (u8, u8, u8) = crate::theme::ACCENT_ROLE.dark;

/// The foreground escape for `rgb` in `mode`, through the one capability
/// decision ([`crate::caps::mode_sgr`]).
fn tone(mode: ColorMode, rgb: (u8, u8, u8)) -> String {
    crate::caps::mode_sgr(mode, rgb)
}

/// The muted grey of labels and hints.
fn muted(mode: ColorMode) -> String {
    tone(mode, MUTED_RGB)
}

/// The accent teal.
fn accent(mode: ColorMode) -> String {
    tone(mode, ACCENT_RGB)
}

fn paint(text: &str, sgr: &str) -> String {
    if sgr.is_empty() || text.is_empty() {
        text.to_string()
    } else {
        format!("{sgr}{text}\x1b[0m")
    }
}

/// `the SecureVector harness`: muted, `SecureVector` in the accent.
pub fn harness_by_line(mode: ColorMode) -> String {
    const NAME: &str = crate::brand::COMPANY;
    let (lead, tail) = crate::HARNESS_BY
        .split_once(NAME)
        .unwrap_or((crate::HARNESS_BY, ""));
    let name = if crate::HARNESS_BY.contains(NAME) {
        NAME
    } else {
        ""
    };
    let mut out = String::new();
    for (text, sgr) in [
        (lead, muted(mode)),
        (name, accent(mode)),
        (tail, muted(mode)),
    ] {
        if !text.is_empty() {
            out.push_str(&paint(text, &sgr));
        }
    }
    out
}

/// `text` cut to `width` columns: at the last ` · ` that fits, else with
/// `…`.
fn fit_parts(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    for part in text.split(" · ") {
        let next = if out.is_empty() {
            part.to_string()
        } else {
            format!("{out} · {part}")
        };
        if next.width() > width {
            break;
        }
        out = next;
    }
    if !out.is_empty() {
        return out;
    }
    let mut cut = String::new();
    for c in text.chars() {
        if (cut.clone() + &c.to_string()).width() + 1 > width {
            break;
        }
        cut.push(c);
    }
    format!("{cut}{}", crate::glyph("…", "~"))
}

/// What the welcome block shows.
#[derive(Debug, Clone)]
pub struct Welcome<'a> {
    pub mode: ColorMode,
    /// The Guardian beside the wordmark (`GOVRUN_MASCOT=off` turns it off;
    /// the pane also drops it under 20 terminal rows).
    pub mascot: bool,
    /// The model id, plain.
    pub model: &'a str,
    /// The rest of the model line, muted: `window 200k · observed · …`.
    pub facts: &'a str,
    /// The command list: (command, what it does), the command in the
    /// accent and the description muted.
    pub commands: &'a [(&'a str, &'a str)],
    /// Columns for the block, the mascot included.
    pub width: usize,
    /// One muted line after the command list (the launcher line); empty
    /// for none. It goes first when rows run short.
    pub note: &'a str,
    /// The Idle animation's tick ([`govrun_mascot::TICKS_PER_SECOND`] a
    /// second); 0 is the still frame.
    pub tick: u32,
    /// The Guardian's scale: [`welcome_scale`] for the terminal's size.
    pub scale: Scale,
}

/// How `GOVRUN_MASCOT` asks for the bot on the welcome screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MascotMode {
    /// `off` or `0`: no bot.
    Off,
    /// `still`: frame 0 only (screenshots, render tests).
    Still,
    /// Anything else: the Idle animation.
    Animate,
}

impl MascotMode {
    pub fn from_env(v: Option<&str>) -> MascotMode {
        match v.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("off") | Some("0") => MascotMode::Off,
            Some("still") => MascotMode::Still,
            _ => MascotMode::Animate,
        }
    }

    /// The tick to draw `elapsed` after the screen opened.
    pub fn tick(self, elapsed: std::time::Duration) -> u32 {
        match self {
            MascotMode::Animate => {
                (elapsed.as_millis() * u128::from(govrun_mascot::TICKS_PER_SECOND) / 1000) as u32
            }
            _ => 0,
        }
    }
}

/// The glyph set of this process's terminal, detected once.
fn terminal_glyphs() -> govrun_mascot::GlyphSet {
    static GLYPHS: std::sync::OnceLock<govrun_mascot::GlyphSet> = std::sync::OnceLock::new();
    *GLYPHS.get_or_init(govrun_mascot::GlyphSet::detect)
}

/// The Guardian's Idle rows for `tick` at `mode`, drawn by the mascot's
/// renderer at the terminal's welcome scale ([`ambient_scale`]; shaded
/// glyphs when there is no colour).
pub fn bot_rows(tick: u32, mode: ColorMode) -> Vec<String> {
    bot_rows_at(tick, mode, ambient_scale())
}

/// [`bot_rows`] at an explicit `scale`.
pub fn bot_rows_at(tick: u32, mode: ColorMode, scale: Scale) -> Vec<String> {
    bot_rows_scaled(tick, mode, terminal_glyphs(), scale)
}

/// [`bot_rows`] with the terminal's glyph set: half blocks on the Linux
/// console, ASCII (and no colour, so no escape bytes) where there are no
/// VT escapes or `TERM=dumb`.
pub fn bot_rows_with(tick: u32, mode: ColorMode, glyphs: govrun_mascot::GlyphSet) -> Vec<String> {
    bot_rows_scaled(tick, mode, glyphs, ambient_scale())
}

/// [`bot_rows_with`] at an explicit `scale`. Every glyph set fills the
/// same `scale.cols()` by `scale.rows()` box.
pub fn bot_rows_scaled(
    tick: u32,
    mode: ColorMode,
    glyphs: govrun_mascot::GlyphSet,
    scale: Scale,
) -> Vec<String> {
    let depth = if glyphs == govrun_mascot::GlyphSet::Ascii {
        govrun_mascot::ColorDepth::Mono
    } else {
        govrun_mascot::ColorDepth::from(mode)
    };
    govrun_mascot::render_frame_with(govrun_mascot::Mood::Idle, tick, depth, scale, glyphs).rows
}

/// The Guardian's size on the welcome screens: (columns, rows), at the
/// terminal's welcome scale ([`ambient_scale`]).
pub fn bot_size() -> (usize, usize) {
    bot_size_at(ambient_scale())
}

/// [`bot_size`] at an explicit `scale`.
pub fn bot_size_at(scale: Scale) -> (usize, usize) {
    let rows = bot_rows_at(0, ColorMode::None, scale);
    let w = rows.iter().map(|r| r.width()).max().unwrap_or(0);
    (w, rows.len())
}

/// The Idle frame for `tick` in full colour: equal keys mean nothing to
/// redraw (the plain glyphs can stay the same while the colours move).
pub fn idle_frame_key(tick: u32) -> Vec<String> {
    bot_rows(tick, ColorMode::TrueColor)
}

/// The welcome block's rows, at most `max_rows` of them, each one ANSI
/// string with no gutter. When rows run short the command rows go first
/// (from the bottom), then the model line, then the wordmark; the mascot
/// stays.
pub fn welcome_block(w: &Welcome, max_rows: usize) -> Vec<String> {
    let mascot: Vec<String> = if w.mascot {
        bot_rows_at(w.tick, w.mode, w.scale)
    } else {
        Vec::new()
    };
    let mascot_w = mascot
        .iter()
        .map(|r| govrun_mascot::strip_ansi(r).width())
        .max()
        .unwrap_or(0);
    let text_w = if mascot.is_empty() {
        w.width
    } else {
        w.width.saturating_sub(mascot_w + WELCOME_GAP)
    };
    let mut words = crate::wordmark::wordmark(w.mode);
    words.push(harness_by_line(w.mode));
    let model_line = if w.model.is_empty() {
        String::new()
    } else if w.facts.is_empty() {
        crate::sanitize(w.model)
    } else {
        let model = crate::sanitize(w.model);
        let facts = fit_parts(w.facts, text_w.saturating_sub(model.width() + 3));
        if facts.is_empty() {
            model
        } else {
            format!("{model}{}", paint(&format!(" · {facts}"), &muted(w.mode)))
        }
    };
    let command = |(c, what): &(&str, &str)| {
        let desc = fit_parts(what, text_w.saturating_sub(COMMAND_COLS));
        format!(
            "{}{}{}",
            paint(c, &accent(w.mode)),
            " ".repeat(COMMAND_COLS.saturating_sub(c.width())),
            paint(&desc, &muted(w.mode))
        )
    };
    let note_line = if w.note.is_empty() {
        String::new()
    } else {
        paint(&fit_parts(w.note, text_w), &muted(w.mode))
    };
    let build_with = |words_on: bool, model_on: bool, commands: usize, note: bool| -> Vec<String> {
        let mut right = Vec::new();
        if words_on {
            right.extend(words.iter().cloned());
        }
        if model_on && !model_line.is_empty() {
            if !right.is_empty() {
                right.push(String::new());
            }
            right.push(model_line.clone());
        }
        if commands > 0 {
            if !right.is_empty() {
                right.push(String::new());
            }
            right.extend(w.commands.iter().take(commands).map(command));
        }
        if note && !note_line.is_empty() {
            right.push(note_line.clone());
        }
        right
    };
    let build = |words_on: bool, model_on: bool, commands: usize| {
        build_with(words_on, model_on, commands, false)
    };
    let mut tries = Vec::new();
    if !w.note.is_empty() && !w.commands.is_empty() {
        tries.push(build_with(true, true, w.commands.len(), true));
    }
    for n in (1..=w.commands.len()).rev() {
        tries.push(build(true, true, n));
    }
    tries.push(build(true, true, 0));
    tries.push(build(true, false, 0));
    tries.push(Vec::new());
    let right = tries
        .into_iter()
        .find(|r| r.len().max(mascot.len()) <= max_rows)
        .unwrap_or_default();
    let n = right.len().max(mascot.len()).min(max_rows);
    (0..n)
        .map(|i| {
            let mut row = String::new();
            if !mascot.is_empty() {
                let m = mascot.get(i).map(String::as_str).unwrap_or("");
                row.push_str(m);
                let pad = mascot_w - govrun_mascot::strip_ansi(m).width();
                row.push_str(&" ".repeat(pad + WELCOME_GAP));
            }
            if let Some(r) = right.get(i) {
                row.push_str(r);
            }
            row.trim_end_matches(' ').to_string()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMDS: [(&str, &str); 3] = [
        ("g", "governance"),
        ("/model", "pick a model"),
        ("?", "every key"),
    ];

    fn w(mascot: bool) -> Welcome<'static> {
        Welcome {
            mode: ColorMode::None,
            mascot,
            model: "claude-sonnet-5",
            facts: "window 1M · observed · .govrun/brief.md found",
            commands: &CMDS,
            width: 120,
            tick: 0,
            note: "",
            scale: Scale::Welcome,
        }
    }

    fn plain(rows: &[String]) -> Vec<String> {
        rows.iter().map(|r| govrun_mascot::strip_ansi(r)).collect()
    }

    #[test]
    fn harness_by_sits_under_the_letters_then_the_model_and_the_commands() {
        let rows = plain(&welcome_block(&w(true), 20));
        let col = bot_size_at(Scale::Welcome).0 + WELCOME_GAP;
        let wm = crate::WORDMARK_ROWS_PLAIN;
        // Columns, not bytes: the bot's shaded glyphs are multi-byte.
        let at = |r: &str| r.chars().skip(col).collect::<String>();
        let width = |r: &str| r.chars().count();
        assert!(at(&rows[0]).starts_with("GovRun"), "{rows:#?}");
        assert_eq!(at(&rows[wm]), crate::HARNESS_BY, "{rows:#?}");
        assert!(width(&rows[wm + 1]) <= col, "blank: {rows:#?}");
        assert!(
            at(&rows[wm + 2]).starts_with("claude-sonnet-5"),
            "{rows:#?}"
        );
        assert!(width(&rows[wm + 3]) <= col, "blank: {rows:#?}");
        assert_eq!(at(&rows[wm + 4]), "g        governance");
        assert_eq!(at(&rows[wm + 5]), "/model   pick a model");
        assert_eq!(rows.len(), wm + 7);
    }

    #[test]
    fn short_rows_drop_commands_then_the_model_then_the_wordmark() {
        let wm = crate::WORDMARK_ROWS_PLAIN;
        // Without the bot, the text alone decides what fits: the wordmark
        // and `harness by`, a blank, the model, a blank, then commands.
        let rows = plain(&welcome_block(&w(false), wm + 5));
        assert!(rows.iter().any(|r| r.contains("governance")));
        assert!(!rows.iter().any(|r| r.contains("pick a model")));
        let rows = plain(&welcome_block(&w(false), wm + 3));
        assert!(rows.iter().any(|r| r.contains("claude-sonnet-5")));
        assert!(!rows.iter().any(|r| r.contains("governance")));
        let rows = plain(&welcome_block(&w(false), wm + 2));
        assert!(!rows.iter().any(|r| r.contains("claude-sonnet-5")));
        assert!(rows.iter().any(|r| r.contains("GovRun")));
        // The bot stays when even the wordmark does not fit.
        // The bot's first rows stay even when only the top of it fits; the
        // eye row is the third, so three rows show it and nothing else.
        let rows = plain(&welcome_block(&w(true), 3));
        assert_eq!(rows.len(), bot_size_at(Scale::Welcome).1.min(3));
        assert!(
            !rows.iter().any(|r| r.contains("claude-sonnet-5")),
            "{rows:#?}"
        );
        let eyes = bot_rows_at(0, ColorMode::None, Scale::Welcome)[2]
            .trim()
            .to_string();
        assert!(rows.iter().any(|r| r.contains(&eyes)), "{rows:#?}");
    }

    #[test]
    fn colour_underline_row_is_text_not_grey_blocks() {
        let mut c = w(true);
        c.mode = ColorMode::TrueColor;
        let rows = welcome_block(&c, 20);
        let row = &rows[crate::WORDMARK_ROWS];
        assert!(govrun_mascot::strip_ansi(row).ends_with(crate::HARNESS_BY));
        // Right of the bot: text only, no grey blocks.
        let under = &row[row.find("\x1b[38;2;122;135;151mthe ").expect("muted")..];
        assert!(!under.contains("122;129;143") && !under.contains("\x1b[48;"));
        assert!(!govrun_mascot::strip_ansi(under).contains('▀'));
        // `SecureVector` in the accent, the rest muted.
        assert!(under.contains("\x1b[38;2;188;212;240mSecureVector"));
        assert!(under.contains("\x1b[38;2;122;135;151mthe "));
        assert!(under.contains("\x1b[38;2;122;135;151m harness"));
        // Long descriptions are cut on a part, never past the width.
        let long = [(
            "/mode",
            "approval: auto (observe) · manual (enforce, ask before risky calls)",
        )];
        let mut n = w(false);
        n.commands = &long;
        n.width = 40;
        let rows = plain(&welcome_block(&n, 20));
        assert!(rows.iter().all(|r| r.width() <= 40), "{rows:#?}");
        assert!(
            rows.iter()
                .any(|r| r == "/mode    approval: auto (observe)"),
            "{rows:#?}"
        );
    }

    #[test]
    fn the_idle_bot_moves_and_still_stays_on_frame_0() {
        // Two seconds: a look move and a blink both fall inside.
        let span = 2 * govrun_mascot::TICKS_PER_SECOND;
        let frames: Vec<Vec<String>> = (0..=span).map(idle_frame_key).collect();
        assert!(
            frames.windows(2).any(|p| p[0] != p[1]),
            "moves within two seconds"
        );
        let still = MascotMode::Still;
        for ms in [0u64, 125, 250, 2000] {
            assert_eq!(still.tick(std::time::Duration::from_millis(ms)), 0);
        }
        assert_eq!(
            MascotMode::Animate.tick(std::time::Duration::from_millis(250)),
            250 * govrun_mascot::TICKS_PER_SECOND / 1000
        );
        assert_eq!(MascotMode::from_env(Some("0")), MascotMode::Off);
        assert_eq!(MascotMode::from_env(Some("off")), MascotMode::Off);
        assert_eq!(MascotMode::from_env(Some("still")), MascotMode::Still);
        assert_eq!(MascotMode::from_env(None), MascotMode::Animate);
        // The block draws the tick's frame.
        let mut a = w(true);
        let b0 = welcome_block(&a, 20);
        let moved = (1..=span).find(|t| {
            a.tick = *t;
            welcome_block(&a, 20) != b0
        });
        assert!(moved.is_some());
    }

    #[test]
    fn the_welcome_picks_the_large_bot_from_100_by_30() {
        assert_eq!(welcome_scale(100, 30), Scale::Large);
        assert_eq!(welcome_scale(200, 60), Scale::Large);
        for (c, r) in [(99, 30), (100, 29), (80, 24), (120, 20), (0, 0)] {
            assert_eq!(welcome_scale(c, r), Scale::Welcome, "{c}x{r}");
        }
        assert_ne!(ambient_scale(), Scale::Compact);
        assert_eq!(bot_size_at(Scale::Large), (28, 10));
        assert_eq!(bot_size_at(Scale::Welcome), (14, 5));
        // The block draws the chosen scale, the wordmark to its right.
        let mut big = w(true);
        big.scale = Scale::Large;
        let rows = plain(&welcome_block(&big, 20));
        // The text block is shorter than the large bot, so the bot sets the height.
        assert_eq!(
            rows.len(),
            (crate::WORDMARK_ROWS_PLAIN + 7).max(bot_size_at(Scale::Large).1)
        );
        let col = 28 + WELCOME_GAP;
        let at = |r: &str| r.chars().skip(col).collect::<String>();
        assert!(at(&rows[0]).starts_with("GovRun"), "{rows:#?}");
        assert_eq!(at(&rows[crate::WORDMARK_ROWS_PLAIN]), crate::HARNESS_BY);
        assert!(
            at(&rows[crate::WORDMARK_ROWS_PLAIN + 4]).starts_with("g        governance"),
            "{rows:#?}"
        );
        // Short rows still keep the bot's rows first.
        assert_eq!(plain(&welcome_block(&big, 3)).len(), 3);
        assert_eq!(welcome_block(&big, 10).len(), 10);
    }

    #[test]
    fn every_glyph_set_fits_the_same_box_at_both_welcome_scales() {
        use govrun_mascot::GlyphSet;
        for scale in [Scale::Welcome, Scale::Large] {
            let (cols, rows) = (scale.cols(), scale.rows());
            for glyphs in [GlyphSet::Quadrants, GlyphSet::HalfBlocks, GlyphSet::Ascii] {
                for mode in [ColorMode::TrueColor, ColorMode::Ansi256, ColorMode::None] {
                    let r = bot_rows_scaled(0, mode, glyphs, scale);
                    assert_eq!(r.len(), rows, "{scale:?} {glyphs:?} {mode:?}");
                    for row in &r {
                        assert_eq!(govrun_mascot::strip_ansi(row).width(), cols);
                    }
                }
            }
        }
    }

    #[test]
    fn a_dumb_terminal_gets_a_plain_ascii_bot() {
        let dumb = |k: &str| (k == "TERM").then(|| "dumb".to_string());
        let glyphs = govrun_mascot::GlyphSet::detect_from(&dumb, true);
        for mode in [ColorMode::TrueColor, ColorMode::Ansi256, ColorMode::None] {
            let rows = bot_rows_with(0, mode, glyphs);
            assert!(!rows.is_empty());
            for r in &rows {
                assert!(r.is_ascii() && !r.contains('\x1b'), "{mode:?}: {r:?}");
            }
        }
    }
}
