//! The SecureVector Guardian bot, drawn and animated in the terminal.
//!
//! The bot is a small pixel grid rendered with half-block characters, so each
//! terminal cell carries two vertical pixels. With color it uses truecolor
//! (or a 256-color fallback); without color it falls back to plain ASCII with
//! the same dimensions.

use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use unicode_width::UnicodeWidthStr;

mod caps;
mod icon;
mod image;
mod smooth;
pub mod warden;

pub use caps::{Paint, SYSTEM16, TermCaps, nearest16, nearest256, sixteen_colors, xterm256_rgb};

pub use icon::{ICON_COLS, ICON_PX_ROWS, ICON_ROWS};
pub use image::{
    GUARDIAN_ASK_PNG, GUARDIAN_ICNS, GUARDIAN_PNG, IMAGE_HEIGHT, IMAGE_WIDTH, Renderer, detect,
    detect_from, image_prefix, iterm2_sequence, kitty_delete, kitty_sequence,
};
pub use smooth::{
    COMPACT_FRAME_COLS, COMPACT_FRAME_ROWS, Cell, ColorDepth, GLYPHS, GlyphSet, LARGE_FRAME_COLS,
    LARGE_FRAME_ROWS, Scale, cells_to_rows, compact_frame, render, render_frame, render_frame_with,
    render_with,
};
pub use warden::{
    BLINK_EVERY, DONE_TICKS, TICKS_PER_FRAME, WardenState, face, reduced_motion,
    reduced_motion_from, strip, tint, visor,
};

/// Animation ticks per second.
pub const TICKS_PER_SECOND: u32 = 12;

/// Sprite width in pixels (and terminal columns).
pub const SPRITE_WIDTH: usize = 52;
/// Canvas width: the sprite plus two spare columns each side for head turns.
pub const CANVAS_WIDTH: usize = SPRITE_WIDTH + 4;
/// Sprite height in pixels.
pub const SPRITE_HEIGHT: usize = 44;
/// Canvas height in pixels: the sprite plus two spare rows above and below.
pub const CANVAS_HEIGHT: usize = SPRITE_HEIGHT + 4;
/// Frame height in terminal rows (two pixels per row).
pub const FRAME_ROWS: usize = CANVAS_HEIGHT / 2;

/// Mini grid width in pixels: the Full canvas box-filtered by 2 columns.
pub const MINI_CANVAS_WIDTH: usize = 28;
/// Mini grid height in pixels: the Full canvas box-filtered by 4 rows.
pub const MINI_CANVAS_HEIGHT: usize = 10;
/// Mini frame height in terminal rows (quarter blocks: two pixels per row).
pub const MINI_FRAME_ROWS: usize = MINI_CANVAS_HEIGHT / 2;
/// Mini frame width in terminal columns (quarter blocks: two pixels per column).
pub const MINI_FRAME_COLS: usize = MINI_CANVAS_WIDTH / 2;

// The mini grid must tile the Full canvas exactly, and quarter blocks pack
// 2x2 grid pixels per cell, so every size here must divide evenly. `%`
// rather than `is_multiple_of`, which needs Rust 1.87 (the workspace floor
// is 1.85).
#[allow(clippy::manual_is_multiple_of)]
const _: () = assert!(
    MINI_CANVAS_WIDTH % 2 == 0
        && MINI_CANVAS_HEIGHT % 2 == 0
        && MINI_CANVAS_WIDTH == 2 * crate::icon::ICON_COLS
        && MINI_CANVAS_HEIGHT == crate::icon::ICON_PX_ROWS
);

/// Which rendering of the Guardian to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// 14 columns by 6 rows, derived from the Full pose: banner and working indicator.
    Mini,
    /// 56 columns by 24 rows: the mascot demo only.
    Full,
}

impl Size {
    /// Frame height in terminal rows.
    pub fn rows(self) -> usize {
        match self {
            Size::Mini => MINI_FRAME_ROWS,
            Size::Full => FRAME_ROWS,
        }
    }

    /// Frame width in terminal columns.
    pub fn width(self) -> usize {
        match self {
            Size::Mini => MINI_FRAME_COLS,
            Size::Full => CANVAS_WIDTH,
        }
    }
}

/// The Guardian, one char per pixel: ` ` transparent, `H` highlight, `L` light,
/// `B` base, `S` shade, `D` deep shade, `A` anti-alias edge, `V` visor,
/// `R` visor reflection. Eyes are drawn per frame. Generated offline from
/// an ellipse head and a rounded-rectangle visor, with sphere shading lit
/// from the top left.
const SPRITE: [&str; SPRITE_HEIGHT] = [
    "                                                    ",
    "                                                    ",
    "                      AAAAAAAA                      ",
    "                  AABBBBBBBBBBBBAA                  ",
    "                ABLLLLLLLBBBBBBBBBBA                ",
    "              ALLLLLLLLLLLLBBBBBBBBBBA              ",
    "            ALLLLLLLLLLLLLLLBBBBBBBBBBBA            ",
    "           ALLLHHHHHHHLLLLLLLBBBBBBBBBBBA           ",
    "          BLLHHHHHHHHHHLLLLLLBBBBBBBBBBBBS          ",
    "         BLLHHHHHHHHHHHHLLLLLLBBBBBBBBBBBBS         ",
    "        BLLHHHHHHHHHHHHHLLLLLLBBBBBBBBBBBBSS        ",
    "       ALLLHHHHHHHHHHHHHLLLLLLBBBBBBBBBBBBBSA       ",
    "      ABLLHHHHHHHHHHHHHHLLLLLLBBBBBBBBBBBBBSSA      ",
    "      BLLLHHHHHHHHHHHHHLLLLLLLBBBBBBBBBBBBBSSS      ",
    "     ABLLLHHHHHHHHHHHHHLLLLLLBBBBBBBBBBBBBBBSSA     ",
    "     BLLLLHHHHHHVVVVVVVVVVVVVVVVVVVVBBBBBBBBSDD     ",
    "     BLLLLHHHHHVVVRRRRRRRRRVVVVVVVVVVBBBBBBSSDD     ",
    "     BLLLLLHHHVVVVVVVVVVVVVVVVVVVVVVVVBBBBBSSSD     ",
    "     BLLLLLLHVRVVVVVVVVVVVVVVVVVVVVVVVVBBBBSSSD     ",
    "    BBBLLLLLLVRVVVVVVVVVVVVVVVVVVVVVVVVBBBBSSSDD    ",
    "    BBBLLLLLVRVVVVVVVVVVVVVVVVVVVVVVVVVVBBBSSSDD    ",
    "    BBBBLLLLVVVVVVVVVVVVVVVVVVVVVVVVVVVVBBSSSSDD    ",
    "    BBBBBLLLVVVVVVVVVVVVVVVVVVVVVVVVVVVVBBSSSSDD    ",
    "    BBBBBBLLVVVVVVVVVVVVVVVVVVVVVVVVVVVVBSSSSSDD    ",
    "    BBBBBBBBBVVVVVVVVVVVVVVVVVVVVVVVVVVBBSSSSSDD    ",
    "     BBBBBBBBVVVVVVVVVVVVVVVVVVVVVVVVVVBSSSSSSD     ",
    "     BBBBBBBBBVVVVVVVVVVVVVVVVVVVVVVVVBSSSSSSSD     ",
    "     BBBBBBBBBBVVVVVVVVVVVVVVVVVVVVVVBSSSSSSSDD     ",
    "     BBBBBBBBBBBVVVVVVVVVVVVVVVVVVVVBSSSSSSSSDD     ",
    "     ABBBBBBBBBBBBBBBBBBBBBBBBBBBBBBSSSSSSSSSDA     ",
    "      BBBBBBBBBBBBBBBBBBBBBBBBBBBBBSSSSSSSSSDD      ",
    "      ABBBBBBBBBBBBBBBBBBBBBBBBBBBSSSSSSSSSDDA      ",
    "       ABBBBBBBBBBBBBBBBBBBBBBBBBSSSSSSSSSSDA       ",
    "        SBBBBBBBBBBBBBBBBBBBBBBSSSSSSSSSSSDD        ",
    "         SBBBBBBBBBBBBBBBBBBBSSSSSSSSSSSSDD         ",
    "          SSBBBBBBBBBBBBBBSSSSSSSSSSSSSSDD          ",
    "           ASSSBBBBBBBBSSSSSSSSSSSSSSSDDA           ",
    "            ASSSSSSSSSSSSSSSSSSSSSSSSDDA            ",
    "              ASSSSSSSSSSSSSSSSSSSDDDA              ",
    "                ASDDDSSSSSSSSSSDDDDA                ",
    "                  AADDDDDDDDDDDDAA                  ",
    "                      AAAAAAAA                      ",
    "                                                    ",
    "                                                    ",
];

const TRANSPARENT: u8 = 0;
const HIGHLIGHT: u8 = 1;
const LIGHT: u8 = 2;
const BASE: u8 = 3;
const SHADE: u8 = 4;
const DEEP: u8 = 5;
const EDGE: u8 = 6;
const VISOR: u8 = 7;
const REFLECT: u8 = 8;
const EYE: u8 = 11;
const EYE_SHUT: u8 = 12;

/// Left columns of the two 4-wide eyes, in sprite pixels.
const EYE_COLS: [usize; 2] = [18, 30];
/// Top sprite row of an open eye (6 rows tall, centred in the visor).
const EYE_TOP: usize = 19;

/// An sRGB colour.
pub type Rgb = (u8, u8, u8);

// The mascot's own palette (its body greys, visor, eyes and state tints).
// It is the one palette outside `govrun-tui/src/theme.rs`, allow-listed
// by name in `govrun-tui/tests/colour_literals.rs` (this crate sits under
// govrun-tui and cannot read the theme). On the light theme the screens
// draw the mascot still: its greys in the text tone, a state tint (a
// theme role's dark value) as that role's light value
// (`govrun_tui::theme::mascot_colour`).

const HIGHLIGHT_RGB: Rgb = (252, 253, 255);
const LIGHT_RGB: Rgb = (238, 241, 246);
const BASE_RGB: Rgb = (218, 223, 231);
const SHADE_RGB: Rgb = (172, 179, 192);
/// The ear pods: a neutral grey between base and shade, rimmed in shade.
pub(crate) const POD_RGB: Rgb = (196, 202, 214);
const DEEP_RGB: Rgb = (122, 129, 143);
const EDGE_RGB: Rgb = (78, 82, 92);
const VISOR_RGB: Rgb = (14, 16, 24);
const REFLECT_RGB: Rgb = (60, 68, 88);
const EYE_BRIGHT: Rgb = (225, 245, 255);
const EYE_DIM: Rgb = (105, 135, 160);
const AMBER: Rgb = (255, 176, 0);
const GREEN: Rgb = (40, 200, 110);
/// State colours of the small face ([`warden`]), the same values govrun-tui uses:
/// secondary text is `DOT_HALF` (govrun-tui waiting.rs:16).
pub(crate) const SECONDARY_RGB: Rgb = (0xb4, 0xc0, 0xcc);
/// Warning amber: govrun-tui caps.rs:101.
pub(crate) const WARNING_RGB: Rgb = (0xf5, 0x9e, 0x0b);
/// Danger red: govrun-tui caps.rs:102.
pub(crate) const DANGER_RGB: Rgb = (0xef, 0x44, 0x44);
/// Muted text, the thinking face's second grey: govrun-tui `MUTED_ROLE`.
pub(crate) const MUTED_RGB: Rgb = (0x7a, 0x87, 0x97);
/// The one teal, the working face: govrun-tui `TEAL_ROLE`.
pub(crate) const TEAL_RGB: Rgb = (0x2d, 0xd4, 0xbf);
/// Allow green, the done face: govrun-tui `ALLOW_ROLE`.
pub(crate) const ALLOW_RGB: Rgb = (0x10, 0xb9, 0x81);

/// The bot's current mood, which drives its animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    Idle,
    Working,
    Alert,
    Happy,
}

impl Mood {
    fn to_u8(self) -> u8 {
        match self {
            Mood::Idle => 0,
            Mood::Working => 1,
            Mood::Alert => 2,
            Mood::Happy => 3,
        }
    }

    fn from_u8(v: u8) -> Mood {
        match v {
            1 => Mood::Working,
            2 => Mood::Alert,
            3 => Mood::Happy,
            _ => Mood::Idle,
        }
    }
}

/// How a frame is colored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// Plain ASCII, no escape sequences.
    None,
    /// xterm 256-color escapes.
    Ansi256,
    /// 24-bit truecolor escapes.
    TrueColor,
}

impl ColorMode {
    /// Picks truecolor when `COLORTERM` says so, else 256 colors, and no
    /// colour on a plain (`TERM=dumb`) terminal or under `NO_COLOR`: the
    /// [`TermCaps`] decision for this environment (stdout is not checked;
    /// see [`auto_mode`]).
    pub fn detect() -> ColorMode {
        ColorMode::detect_from(&|k| std::env::var(k).ok())
    }

    /// [`ColorMode::detect`] for `env` lookups.
    pub fn detect_from(env: &dyn Fn(&str) -> Option<String>) -> ColorMode {
        TermCaps::from_env(env, true).mode()
    }
}

/// One rendered frame: rows of equal display width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub rows: Vec<String>,
}

impl Frame {
    /// Display width of the frame, ignoring escape sequences.
    pub fn width(&self) -> usize {
        self.rows
            .first()
            .map(|r| UnicodeWidthStr::width(strip_ansi(r).as_str()))
            .unwrap_or(0)
    }
}

/// True when `NO_COLOR` is set to a non-empty value.
fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// True for a plain terminal (`TERM=dumb`): see [`TermCaps::plain`].
fn dumb_term() -> bool {
    std::env::var("TERM").is_ok_and(|t| t.trim() == "dumb")
}

/// True when color output is allowed: `NO_COLOR` unset or empty, `TERM`
/// not `dumb`, and stdout is a terminal.
pub fn color_enabled() -> bool {
    !no_color() && !dumb_term() && std::io::stdout().is_terminal()
}

/// The color mode to use for stdout: none when color is off, else from `COLORTERM`.
pub fn auto_mode() -> ColorMode {
    if color_enabled() && ansi_supported() {
        ColorMode::detect()
    } else {
        ColorMode::None
    }
}

/// False on a legacy Windows console that cannot interpret ANSI escapes.
#[cfg(windows)]
fn ansi_supported() -> bool {
    crossterm::ansi_support::supports_ansi()
}

#[cfg(not(windows))]
fn ansi_supported() -> bool {
    true
}

/// Renders the bot for `mood` at `tick` in the mode picked from the environment.
pub fn frame_auto(mood: Mood, tick: u32) -> Frame {
    frame(mood, tick, auto_mode())
}

/// Terminal size of stdout as (columns, rows), if known.
pub fn terminal_size() -> Option<(u16, u16)> {
    if std::io::stdout().is_terminal()
        && let Ok((cols, rows)) = crossterm::terminal::size()
        && cols > 0
        && rows > 0
    {
        return Some((cols, rows));
    }
    let env = |k: &str| std::env::var(k).ok()?.trim().parse::<u16>().ok();
    Some((env("COLUMNS")?, env("LINES")?))
}

/// True when a terminal of `size` can hold the `art` frame plus one row.
fn fits(size: Option<(u16, u16)>, art: Size) -> bool {
    size.is_some_and(|(c, r)| c as usize >= art.width() && r as usize > art.rows())
}

/// Eye shape for a given frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Eyes {
    Open,
    Closed,
    Wide,
    Smile,
}

/// Per-frame animation state derived from mood and tick.
struct Pose {
    eyes: Eyes,
    eye_rgb: Rgb,
    /// Head offset in canvas units (dx, dy), each within about -2.5..=2.5:
    /// the eased look plus a slow breathing drift, so the smooth renderer
    /// moves the head by fractions of a cell. The sprite path rounds it.
    head: (f32, f32),
    /// Extra eye offset inside the visor (dx, dy), leading the head turn.
    glance: (f32, f32),
}

impl Pose {
    /// The head offset in whole pixels, for the sprite canvas.
    fn head_px(&self) -> (i32, i32) {
        (
            self.head.0.round().clamp(-2.0, 2.0) as i32,
            self.head.1.round().clamp(-2.0, 2.0) as i32,
        )
    }

    /// The eye offset in whole pixels, for the sprite canvas.
    fn glance_px(&self) -> (i32, i32) {
        (
            self.glance.0.round().clamp(-1.0, 1.0) as i32,
            self.glance.1.round().clamp(-1.0, 1.0) as i32,
        )
    }
}

/// Ticks per look segment: a 16-tick hold followed by an 8-tick eased move.
pub(crate) const LOOK_SEGMENT: u32 = 24;
pub(crate) const LOOK_HOLD: u32 = 16;

/// The look sequence: (head offset, eye offset) per hold. Centre, left,
/// centre, right, centre, up, centre, down.
const LOOKS: [((i32, i32), (i32, i32)); 8] = [
    ((0, 0), (0, 0)),
    ((-2, 0), (-1, 0)),
    ((0, 0), (0, 0)),
    ((2, 0), (1, 0)),
    ((0, 0), (0, 0)),
    ((0, -2), (0, -1)),
    ((0, 0), (0, 0)),
    ((0, 1), (0, 1)),
];

/// Hermite ease between 0 and 1.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Head and eye offsets at `tick`: holds, then an eased move to the next
/// look, the eyes leading the head by half a move.
fn look(tick: u32) -> ((f32, f32), (f32, f32)) {
    let seg = ((tick / LOOK_SEGMENT) as usize) % LOOKS.len();
    let (head, eyes) = LOOKS[seg];
    let (next_head, next_eyes) = LOOKS[(seg + 1) % LOOKS.len()];
    let f = |v: (i32, i32)| (v.0 as f32, v.1 as f32);
    let (head, next_head, eyes, next_eyes) = (f(head), f(next_head), f(eyes), f(next_eyes));
    let into_move = tick % LOOK_SEGMENT;
    if into_move < LOOK_HOLD {
        return (head, eyes);
    }
    let t = (into_move - LOOK_HOLD) as f32 / (LOOK_SEGMENT - LOOK_HOLD) as f32;
    let mix = |a: (f32, f32), b: (f32, f32), k: f32| (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k);
    (
        mix(head, next_head, ease(t)),
        mix(eyes, next_eyes, ease((t * 2.0).min(1.0))),
    )
}

/// The slow breathing drift added to every idle and working pose: a sine
/// bob of under one canvas unit, with a slower, smaller sway.
fn breathe(tick: u32) -> (f32, f32) {
    let t = tick as f32 / TICKS_PER_SECOND as f32;
    (
        0.35 * (t * std::f32::consts::TAU / 5.3).sin(),
        0.7 * (t * std::f32::consts::TAU / 3.4).sin(),
    )
}

/// A smooth 0..=1 pulse with period `seconds`.
fn pulse(tick: u32, seconds: f32) -> f32 {
    let t = tick as f32 / TICKS_PER_SECOND as f32;
    0.5 + 0.5 * (t * std::f32::consts::TAU / seconds).sin()
}

/// A blend of two colours by `k` in 0..=1.
fn mix_rgb(a: Rgb, b: Rgb, k: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * k).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn pose(mood: Mood, tick: u32) -> Pose {
    match mood {
        Mood::Idle => {
            let ((hx, hy), glance) = look(tick);
            let (bx, by) = breathe(tick);
            Pose {
                eyes: if tick % 24 == 23 {
                    Eyes::Closed
                } else {
                    Eyes::Open
                },
                eye_rgb: EYE_BRIGHT,
                head: (hx + bx, hy + by),
                glance,
            }
        }
        Mood::Working => {
            let ((hx, hy), (gx, gy)) = look(tick);
            let (bx, by) = breathe(tick);
            let t = tick as f32 / TICKS_PER_SECOND as f32;
            Pose {
                eyes: Eyes::Open,
                // The eyes glow in a slow pulse and scan side to side.
                eye_rgb: mix_rgb(EYE_DIM, EYE_BRIGHT, pulse(tick, 1.6)),
                head: (hx + bx, hy + by),
                glance: (gx + 0.8 * (t * std::f32::consts::TAU / 2.6).sin(), gy),
            }
        }
        Mood::Alert => Pose {
            eyes: Eyes::Wide,
            eye_rgb: AMBER,
            head: (0.0, 0.0),
            glance: (0.0, 0.0),
        },
        Mood::Happy => Pose {
            eyes: Eyes::Smile,
            eye_rgb: GREEN,
            // A gentle bounce.
            head: (
                0.0,
                0.5 + 0.5 * (tick as f32 * std::f32::consts::TAU / 8.0).sin(),
            ),
            glance: (0.0, 0.0),
        },
    }
}

fn index_of(c: u8) -> u8 {
    match c {
        b'H' => HIGHLIGHT,
        b'L' => LIGHT,
        b'B' => BASE,
        b'S' => SHADE,
        b'D' => DEEP,
        b'A' => EDGE,
        b'V' => VISOR,
        b'R' => REFLECT,
        _ => TRANSPARENT,
    }
}

/// Builds the pixel canvas (palette indices) for a pose.
fn canvas(p: &Pose) -> Vec<[u8; CANVAS_WIDTH]> {
    let mut sprite: Vec<[u8; SPRITE_WIDTH]> = SPRITE
        .iter()
        .map(|row| {
            let mut out = [TRANSPARENT; SPRITE_WIDTH];
            for (i, b) in row.bytes().enumerate() {
                out[i] = index_of(b);
            }
            out
        })
        .collect();

    let mut put = |x: usize, y: usize, v: u8| {
        if matches!(sprite[y][x], VISOR | REFLECT) {
            sprite[y][x] = v;
        }
    };
    let glance = p.glance_px();
    let t = (EYE_TOP as i32 + glance.1) as usize;
    for &col in &EYE_COLS {
        let x = (col as i32 + glance.0) as usize;
        match p.eyes {
            Eyes::Open => {
                // 4x6 oval: corners of the top and bottom rows stay dark.
                for y in t..t + 6 {
                    let (from, to) = if y == t || y == t + 5 {
                        (x + 1, x + 2)
                    } else {
                        (x, x + 3)
                    };
                    for xx in from..=to {
                        put(xx, y, EYE);
                    }
                }
            }
            Eyes::Closed => {
                for xx in x..x + 4 {
                    put(xx, t + 4, EYE_SHUT);
                }
                put(x + 1, t + 5, EYE_SHUT);
                put(x + 2, t + 5, EYE_SHUT);
            }
            Eyes::Wide => {
                // 4x8 oval, one row taller above and below.
                for y in t - 1..t + 7 {
                    let (from, to) = if y == t - 1 || y == t + 6 {
                        (x + 1, x + 2)
                    } else {
                        (x, x + 3)
                    };
                    for xx in from..=to {
                        put(xx, y, EYE);
                    }
                }
            }
            Eyes::Smile => {
                // A `^` arc two pixels thick.
                for (dy, xs) in [
                    (0, [x + 1, x + 2, x + 1, x + 2]),
                    (1, [x, x + 1, x + 2, x + 3]),
                    (2, [x - 1, x, x + 3, x + 4]),
                    (3, [x - 2, x - 1, x + 4, x + 5]),
                ] {
                    for xx in xs {
                        put(xx, t + dy, EYE);
                    }
                }
            }
        }
    }

    let head = p.head_px();
    let top = (2 + head.1) as usize;
    let left = (2 + head.0) as usize;
    let mut out = vec![[TRANSPARENT; CANVAS_WIDTH]; CANVAS_HEIGHT];
    for (i, row) in sprite.into_iter().enumerate() {
        out[top + i][left..left + SPRITE_WIDTH].copy_from_slice(&row);
    }
    out
}

fn rgb_of(index: u8, p: &Pose) -> Option<Rgb> {
    match index {
        HIGHLIGHT => Some(HIGHLIGHT_RGB),
        LIGHT => Some(LIGHT_RGB),
        BASE => Some(BASE_RGB),
        SHADE => Some(SHADE_RGB),
        DEEP => Some(DEEP_RGB),
        EDGE => Some(EDGE_RGB),
        VISOR => Some(VISOR_RGB),
        REFLECT => Some(REFLECT_RGB),
        EYE | EYE_SHUT => Some(p.eye_rgb),
        _ => None,
    }
}

/// ASCII glyph and priority for the no-color fallback.
fn ascii_of(index: u8) -> (char, u8) {
    match index {
        EYE => ('O', 9),
        EYE_SHUT => ('_', 9),
        VISOR | REFLECT => ('@', 7),
        HIGHLIGHT | LIGHT | BASE => ('#', 5),
        SHADE | DEEP => ('%', 4),
        EDGE => ('.', 2),
        _ => (' ', 0),
    }
}

const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

fn dist2(a: Rgb, b: Rgb) -> u32 {
    let d = |x: u8, y: u8| (x as i32 - y as i32).pow(2) as u32;
    d(a.0, b.0) + d(a.1, b.1) + d(a.2, b.2)
}

/// Nearest xterm 256-color index: the 6x6x6 cube or the 232-255 gray ramp.
fn to_256(c: Rgb) -> u8 {
    let nearest = |v: u8| {
        (0..6)
            .min_by_key(|&i| (CUBE_LEVELS[i] as i32 - v as i32).abs())
            .unwrap_or(0)
    };
    let (r, g, b) = (nearest(c.0), nearest(c.1), nearest(c.2));
    let cube_rgb = (CUBE_LEVELS[r], CUBE_LEVELS[g], CUBE_LEVELS[b]);
    let cube = (16 + 36 * r + 6 * g + b) as u8;
    let avg = (c.0 as u32 + c.1 as u32 + c.2 as u32) / 3;
    let step = ((avg.saturating_sub(8) + 5) / 10).min(23);
    let level = (8 + 10 * step) as u8;
    if dist2(c, (level, level, level)) < dist2(c, cube_rgb) {
        232 + step as u8
    } else {
        cube
    }
}

fn fg(mode: ColorMode, c: Rgb) -> String {
    match mode {
        ColorMode::TrueColor => format!("\x1b[38;2;{};{};{}m", c.0, c.1, c.2),
        _ => format!("\x1b[38;5;{}m", to_256(c)),
    }
}

fn bg(mode: ColorMode, c: Rgb) -> String {
    match mode {
        ColorMode::TrueColor => format!("\x1b[48;2;{};{};{}m", c.0, c.1, c.2),
        _ => format!("\x1b[48;5;{}m", to_256(c)),
    }
}

/// Renders the bot for `mood` at `tick` in an explicit color mode. Pure: reads no env.
pub fn frame(mood: Mood, tick: u32, mode: ColorMode) -> Frame {
    let p = pose(mood, tick);
    let px = canvas(&p);
    let rows: Vec<&[u8]> = px.iter().map(|r| &r[..]).collect();
    pack(&rows, &p, mode)
}

/// Renders the 14x6 mini bot for `mood` at `tick`: the supersampled
/// Guardian ([`render`] at [`Scale::Welcome`]) in colour; for
/// [`ColorMode::None`] it is [`ColorDepth::Mono`] in [`GlyphSet::Ascii`]
/// (`O` eyes, a brightness ramp). Pure: reads no env; repeated poses come
/// from a cache. For block and shade glyphs without colour call
/// `render_frame(mood, tick, ColorDepth::Mono, Scale::Welcome)`.
pub fn mini_frame(mood: Mood, tick: u32, mode: ColorMode) -> Frame {
    if mode == ColorMode::None {
        return Frame {
            rows: smooth::ascii_rows(mood, tick, Scale::Welcome),
        };
    }
    render_frame(mood, tick, mode, Scale::Welcome)
}

/// Renders the bot at `size`. Pure: reads no env.
pub fn frame_sized(mood: Mood, tick: u32, mode: ColorMode, size: Size) -> Frame {
    match size {
        Size::Mini => mini_frame(mood, tick, mode),
        Size::Full => frame(mood, tick, mode),
    }
}

/// Quarter-block glyph for a 2x2 mask (top-left, top-right, bottom-left,
/// bottom-right), true where the pixel takes the foreground color.
fn quad_glyph(mask: [bool; 4]) -> char {
    match mask {
        [false, false, false, false] => ' ',
        [true, true, true, true] => '█',
        [true, true, false, false] => '▀',
        [false, false, true, true] => '▄',
        [true, false, true, false] => '▌',
        [false, true, false, true] => '▐',
        [true, false, false, false] => '▘',
        [false, true, false, false] => '▝',
        [false, false, true, false] => '▖',
        [false, false, false, true] => '▗',
        [true, false, false, true] => '▚',
        [false, true, true, false] => '▞',
        [true, true, true, false] => '▛',
        [true, true, false, true] => '▜',
        [true, false, true, true] => '▙',
        [false, true, true, true] => '▟',
    }
}

/// Packs pixel rows two at a time into half-block (or ASCII) terminal rows.
fn pack(px: &[&[u8]], p: &Pose, mode: ColorMode) -> Frame {
    let mut rows = Vec::with_capacity(px.len() / 2);
    for pair in px.chunks(2) {
        let (top, bottom) = (pair[0], pair[1]);
        let mut row = String::new();
        for x in 0..top.len() {
            if mode == ColorMode::None {
                let (a, pa) = ascii_of(top[x]);
                let (b, pb) = ascii_of(bottom[x]);
                row.push(if pb > pa { b } else { a });
                continue;
            }
            match (rgb_of(top[x], p), rgb_of(bottom[x], p)) {
                (None, None) => row.push_str("\x1b[0m "),
                (Some(t), None) => {
                    row.push_str("\x1b[0m");
                    row.push_str(&fg(mode, t));
                    row.push('▀');
                }
                (None, Some(b)) => {
                    row.push_str("\x1b[0m");
                    row.push_str(&fg(mode, b));
                    row.push('▄');
                }
                (Some(t), Some(b)) if t == b => {
                    row.push_str("\x1b[0m");
                    row.push_str(&fg(mode, t));
                    row.push('█');
                }
                (Some(t), Some(b)) => {
                    row.push_str(&fg(mode, t));
                    row.push_str(&bg(mode, b));
                    row.push('▀');
                }
            }
        }
        if mode != ColorMode::None {
            row.push_str("\x1b[0m");
        }
        rows.push(row);
    }
    Frame { rows }
}

/// Removes ANSI CSI escape sequences from `s`.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if ('@'..='~').contains(&n) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The banner's words, from the caller (the brand strings live in
/// `govrun-tui`'s brand module, which depends on this crate): the name
/// before the version, the tagline, and the line under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BannerText<'a> {
    pub name: &'a str,
    pub tagline: &'a str,
    pub watch: &'a str,
}

/// The banner's name: bold in the terminal's own foreground (the
/// accent is the header's `◆` alone, and colour means state).
const NAME: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

/// Width `banner` lays out for: wide enough for the side-by-side layout.
pub const BANNER_DEFAULT_WIDTH: usize = 120;

/// The mini Idle bot at tick 0 with the name, tagline and watch line to its
/// right, laid out for `BANNER_DEFAULT_WIDTH` columns.
pub fn banner(text: BannerText<'_>, version: &str, mode: ColorMode) -> String {
    banner_at(text, version, mode, BANNER_DEFAULT_WIDTH)
}

/// The banner for a terminal `width` columns wide: the 14x6 mini bot with
/// the three text lines on its rows 2 to 4, to its right, or, when the terminal
/// is narrower than the bot plus the longest line, the bot above the text. Pure.
pub fn banner_at(text: BannerText<'_>, version: &str, mode: ColorMode, width: usize) -> String {
    banner_layout(
        &mini_frame(Mood::Idle, 0, mode).rows,
        text,
        version,
        mode,
        width,
    )
}

/// The banner with an explicit `renderer`: `None` (`GOVRUN_MASCOT=off`)
/// gives the three text lines alone; an image renderer on a tty draws the
/// Guardian image in the bot's 14x6 cell box with the same text layout as
/// `banner_at`; otherwise block art. An image is never emitted when `tty`
/// is false.
pub fn banner_with(
    text: BannerText<'_>,
    version: &str,
    mode: ColorMode,
    width: usize,
    renderer: Option<Renderer>,
    tty: bool,
) -> String {
    match renderer {
        None => banner_layout(&[], text, version, mode, width),
        Some(r) if r.is_image() && tty => {
            let blank = vec![" ".repeat(MINI_FRAME_COLS); MINI_FRAME_ROWS];
            let laid = banner_layout(&blank, text, version, mode, width);
            format!("{}{laid}", image_prefix(r, tty))
        }
        Some(_) => banner_at(text, version, mode, width),
    }
}

/// Lays out the name, tagline and watch line beside (or below) `art` rows.
fn banner_layout(
    art: &[String],
    words: BannerText<'_>,
    version: &str,
    mode: ColorMode,
    width: usize,
) -> String {
    let plain_name = format!("{} {version}", words.name);
    let name = if mode == ColorMode::None {
        plain_name.clone()
    } else {
        format!("{NAME}{plain_name}{RESET}")
    };
    let text = [
        (name, plain_name.width()),
        (words.tagline.to_string(), words.tagline.width()),
        (words.watch.to_string(), words.watch.width()),
    ];
    let longest = text.iter().map(|(_, w)| *w).max().unwrap_or(0);
    let lines: Vec<String> = if art.is_empty() {
        text.iter().map(|(t, _)| t.clone()).collect()
    } else if width >= MINI_FRAME_COLS + 2 + longest {
        // Text on rows 1 to 3 of the six, vertically centred beside the bot.
        art.iter()
            .enumerate()
            .map(
                |(i, row)| match i.checked_sub(1).and_then(|j| text.get(j)) {
                    Some((t, _)) => format!("{row}  {t}"),
                    None => row.trim_end().to_string(),
                },
            )
            .collect()
    } else {
        art.iter()
            .map(|r| r.trim_end().to_string())
            .chain(text.iter().map(|(t, _)| t.clone()))
            .collect()
    };
    lines.join("\n")
}

/// `banner_with` in the mode, width and renderer picked from the environment.
pub fn banner_auto(text: BannerText<'_>, version: &str) -> String {
    let width = terminal_size().map(|(c, _)| c as usize).unwrap_or(80);
    let tty = std::io::stdout().is_terminal();
    banner_with(text, version, auto_mode(), width, detect(), tty)
}

fn print_static(mood: Mood, mode: ColorMode, size: Size) {
    let f = frame_sized(mood, 0, mode, size);
    let mut out = std::io::stdout().lock();
    for row in &f.rows {
        let _ = writeln!(out, "{}", row.trim_end());
    }
    let _ = out.flush();
}

struct Running {
    mood: Arc<AtomicU8>,
    stop: Arc<AtomicBool>,
    drew: Arc<AtomicBool>,
    rows: usize,
    handle: Option<JoinHandle<()>>,
    /// Set when the bot was drawn as an image.
    image: Option<Renderer>,
}

/// Guard for the bot drawn in place on stdout at 8 fps from a background thread.
///
/// While it is animating, the animator owns stdout: stop it (`stop` or
/// `stop_and_clear`) before any other stdout writer runs, the PTY pump in
/// particular. Dropping it clears the frame region.
///
/// Behaviour by environment: stdout not a terminal, nothing is written; a
/// terminal with a non-empty `NO_COLOR`, or too small for the frame (fewer columns than
/// the frame width or fewer rows than the frame height plus one), one static
/// frame is printed and nothing animates. The cursor is never hidden, so an
/// interrupt or panic cannot leave it invisible. If the terminal shrinks below
/// the frame size while animating, the animation stops drawing.
pub struct Animator {
    running: Option<Running>,
}

impl Animator {
    /// Starts animating the 14x6 mini bot in `mood`, or prints a single
    /// static frame (see type docs).
    pub fn start(mood: Mood) -> Animator {
        Animator::start_sized(mood, Size::Mini)
    }

    /// Starts animating the bot at `size`, or prints a single static frame.
    /// The mini bot follows `detect()`: block art by default, nothing with
    /// `GOVRUN_MASCOT=off`, and with `GOVRUN_MASCOT=image` the rendered
    /// Guardian under Kitty or iTerm2 (drawn once, no animation).
    pub fn start_sized(mood: Mood, size: Size) -> Animator {
        if !std::io::stdout().is_terminal() {
            return Animator { running: None };
        }
        if size == Size::Mini {
            match detect() {
                None => return Animator { running: None },
                Some(r) if r.is_image() && fits(terminal_size(), size) => {
                    return Animator::start_image(mood, r);
                }
                Some(_) => {}
            }
        }
        let color = !no_color() && !dumb_term() && ansi_supported();
        if !color || !fits(terminal_size(), size) {
            let mode = if color {
                ColorMode::detect()
            } else {
                ColorMode::None
            };
            print_static(mood, mode, size);
            return Animator { running: None };
        }
        let mode = ColorMode::detect();
        let mood_cell = Arc::new(AtomicU8::new(mood.to_u8()));
        let stop = Arc::new(AtomicBool::new(false));
        let drew = Arc::new(AtomicBool::new(false));
        let (m, s, d) = (Arc::clone(&mood_cell), Arc::clone(&stop), Arc::clone(&drew));
        let handle = thread::spawn(move || {
            let mut out = std::io::stdout();
            let mut tick: u32 = 0;
            while !s.load(Ordering::Relaxed) {
                if !fits(terminal_size(), size) {
                    break;
                }
                let f = frame_sized(Mood::from_u8(m.load(Ordering::Relaxed)), tick, mode, size);
                let mut buf = String::new();
                for row in &f.rows {
                    buf.push_str("\r\x1b[K");
                    buf.push_str(row);
                    buf.push('\n');
                }
                buf.push_str(&format!("\x1b[{}A", f.rows.len()));
                let _ = out.write_all(buf.as_bytes());
                let _ = out.flush();
                d.store(true, Ordering::Relaxed);
                tick = tick.wrapping_add(1);
                thread::sleep(Duration::from_millis(1000 / TICKS_PER_SECOND as u64));
            }
        });
        Animator {
            running: Some(Running {
                mood: mood_cell,
                stop,
                drew,
                rows: size.rows(),
                handle: Some(handle),
                image: None,
            }),
        }
    }

    /// Draws the Guardian image once (Kitty or iTerm2). The rendered bot has
    /// no closed-eye frame, so image mode does not animate.
    fn start_image(mood: Mood, renderer: Renderer) -> Animator {
        let mut out = std::io::stdout();
        let _ = out.write_all(image_prefix(renderer, true).as_bytes());
        let _ = out.flush();
        let mood_cell = Arc::new(AtomicU8::new(mood.to_u8()));
        let stop = Arc::new(AtomicBool::new(false));
        let drew = Arc::new(AtomicBool::new(true));
        let handle: Option<JoinHandle<()>> = None;
        Animator {
            running: Some(Running {
                mood: mood_cell,
                stop,
                drew,
                rows: MINI_FRAME_ROWS,
                handle,
                image: Some(renderer),
            }),
        }
    }

    /// True while a background thread is drawing frames.
    pub fn is_animating(&self) -> bool {
        self.running.is_some()
    }

    /// Changes the mood shown from the next frame on.
    pub fn set_mood(&self, mood: Mood) {
        if let Some(r) = &self.running {
            r.mood.store(mood.to_u8(), Ordering::Relaxed);
        }
    }

    /// Stops animating, leaves the last frame on screen and moves the cursor below it.
    pub fn stop(mut self) {
        self.finish(false);
    }

    /// Stops animating and erases the frame region, leaving the cursor where
    /// the frame started so the caller can print normally.
    pub fn stop_and_clear(mut self) {
        self.finish(true);
    }

    fn finish(&mut self, clear: bool) {
        let Some(mut r) = self.running.take() else {
            return;
        };
        r.stop.store(true, Ordering::Relaxed);
        if let Some(h) = r.handle.take() {
            let _ = h.join();
        }
        if !r.drew.load(Ordering::Relaxed) {
            return;
        }
        let buf = if clear {
            let mut buf = if r.image == Some(Renderer::Kitty) {
                kitty_delete()
            } else {
                String::new()
            };
            buf.push_str(&"\r\x1b[2K\n".repeat(r.rows));
            buf.push_str(&format!("\x1b[{}A", r.rows));
            buf
        } else {
            "\n".repeat(r.rows)
        };
        let mut out = std::io::stdout();
        let _ = out.write_all(buf.as_bytes());
        let _ = out.flush();
    }
}

impl Drop for Animator {
    fn drop(&mut self) {
        self.finish(true);
    }
}

/// Plays Idle, Working, Alert and Happy for equal slices of `seconds`.
///
/// Off a terminal it prints the static plain frame once and returns.
pub fn play_demo(seconds: u64) {
    if !std::io::stdout().is_terminal() {
        print_static(Mood::Idle, ColorMode::None, Size::Full);
        return;
    }
    let anim = Animator::start_sized(Mood::Idle, Size::Full);
    if !anim.is_animating() {
        return;
    }
    let slice = Duration::from_millis(seconds.saturating_mul(1000) / 4);
    for mood in [Mood::Idle, Mood::Working, Mood::Alert, Mood::Happy] {
        anim.set_mood(mood);
        thread::sleep(slice);
    }
    anim.stop_and_clear();
}

#[cfg(test)]
mod tests {
    const TAGLINE: &str = "every tool call governed, live. Every decision in a local audit. Runs offline with a local model.";
    const WATCH_LINE: &str = "the SecureVector harness · guardian on watch";
    const TEXT: BannerText<'static> = BannerText {
        name: "GovRun",
        tagline: TAGLINE,
        watch: WATCH_LINE,
    };
    use super::*;

    const MOODS: [Mood; 4] = [Mood::Idle, Mood::Working, Mood::Alert, Mood::Happy];

    fn dims(f: &Frame) -> (usize, Vec<usize>) {
        let widths = f
            .rows
            .iter()
            .map(|r| UnicodeWidthStr::width(strip_ansi(r).as_str()))
            .collect();
        (f.rows.len(), widths)
    }

    #[test]
    fn sprite_rows_have_fixed_width() {
        for row in SPRITE {
            assert_eq!(row.len(), SPRITE_WIDTH);
        }
    }

    #[test]
    fn frames_have_constant_dimensions_across_moods_and_ticks() {
        let expected = (FRAME_ROWS, vec![CANVAS_WIDTH; FRAME_ROWS]);
        for mode in [ColorMode::None, ColorMode::Ansi256, ColorMode::TrueColor] {
            for mood in MOODS {
                for tick in 0..128 {
                    let f = frame(mood, tick, mode);
                    assert_eq!(dims(&f), expected, "{mood:?} tick {tick} {mode:?}");
                }
            }
        }
        for mood in MOODS {
            for tick in 0..64 {
                assert_eq!(dims(&frame(mood, tick, ColorMode::None)), expected);
            }
        }
    }

    #[test]
    fn no_color_frames_have_no_escapes() {
        for mood in MOODS {
            for tick in 0..64 {
                for row in frame(mood, tick, ColorMode::None).rows {
                    assert!(!row.contains('\x1b'), "{mood:?} tick {tick}");
                }
            }
        }
    }

    #[test]
    fn idle_blinks_within_six_seconds() {
        let blink_ticks: Vec<u32> = (0..(6 * TICKS_PER_SECOND))
            .filter(|t| t % 24 == 23)
            .collect();
        assert!(!blink_ticks.is_empty());
        let mut checked = 0;
        for t in blink_ticks {
            // The sprite path rounds the breathing offset; when the tick
            // before rounds the same, only the eyes differ.
            let (before, at) = (pose(Mood::Idle, t - 1), pose(Mood::Idle, t));
            assert!(matches!(at.eyes, Eyes::Closed), "no blink at tick {t}");
            if before.head_px() != at.head_px() || before.glance_px() != at.glance_px() {
                continue;
            }
            checked += 1;
            let open = frame(Mood::Idle, t - 1, ColorMode::None);
            let shut = frame(Mood::Idle, t, ColorMode::None);
            let differing: Vec<usize> = (0..FRAME_ROWS)
                .filter(|&r| open.rows[r] != shut.rows[r])
                .collect();
            assert!(!differing.is_empty(), "no blink at tick {t}");
            for r in differing {
                assert!(open.rows[r].contains('O'), "row {r} is not an eye row");
            }
        }
        assert!(checked > 0, "every blink tick moved the head");
    }

    fn eye_cols(mood: Mood, t: u32) -> Vec<usize> {
        let f = frame(mood, t, ColorMode::None);
        let row = f
            .rows
            .iter()
            .find(|r| r.contains('O'))
            .cloned()
            .unwrap_or_default();
        row.char_indices()
            .filter(|(_, c)| *c == 'O')
            .map(|(i, _)| i)
            .collect()
    }

    fn head_top(mood: Mood, t: u32) -> usize {
        frame(mood, t, ColorMode::None)
            .rows
            .iter()
            .position(|r| !r.trim().is_empty())
            .unwrap_or(0)
    }

    #[test]
    fn idle_looks_left_right_up_down() {
        // Holds: a segment is LOOK_SEGMENT ticks, the first LOOK_HOLD held.
        // Left is segment 1, right 3, up 5, down 7; sample mid-hold.
        let mid = |seg: u32| seg * LOOK_SEGMENT + LOOK_HOLD / 2;
        let (left, right, up, down) = (mid(1), mid(3), mid(5), mid(7));
        assert_ne!(eye_cols(Mood::Idle, left), eye_cols(Mood::Idle, right));
        assert!(eye_cols(Mood::Idle, left)[0] < eye_cols(Mood::Idle, 4)[0]);
        assert!(eye_cols(Mood::Idle, right)[0] > eye_cols(Mood::Idle, 4)[0]);
        assert!(head_top(Mood::Idle, up) < head_top(Mood::Idle, down));
        assert_ne!(
            eye_cols(Mood::Working, left),
            eye_cols(Mood::Working, right)
        );
    }

    #[test]
    fn alert_head_stays_still() {
        let first = frame(Mood::Alert, 0, ColorMode::None);
        for t in 0..128 {
            assert_eq!(frame(Mood::Alert, t, ColorMode::None), first);
        }
    }

    #[test]
    fn xterm_256_mapping() {
        assert_eq!(to_256((0, 0, 0)), 16);
        assert_eq!(to_256((255, 255, 255)), 231);
        assert_eq!(to_256((95, 135, 175)), 16 + 36 + 12 + 3);
        assert_eq!(to_256((18, 18, 18)), 233);
        assert_eq!(to_256((255, 0, 0)), 196);
    }

    #[test]
    fn truecolor_frame_uses_fg_and_bg() {
        let f = frame(Mood::Idle, 0, ColorMode::TrueColor);
        let all = f.rows.join("\n");
        assert!(all.contains("\x1b[38;2;"));
        assert!(all.contains("\x1b[48;2;"));
        let f = frame(Mood::Idle, 0, ColorMode::Ansi256);
        let all = f.rows.join("\n");
        assert!(all.contains("\x1b[38;5;") && !all.contains("38;2;"));
    }

    #[test]
    fn banner_without_color_is_plain_and_has_text() {
        let b = banner(TEXT, "0.1.0", ColorMode::None);
        assert!(!b.contains('\x1b'));
        let rows: Vec<&str> = b.lines().collect();
        assert_eq!(rows.len(), MINI_FRAME_ROWS);
        assert!(rows[1].ends_with("  GovRun 0.1.0"));
        assert!(rows[2].ends_with(TAGLINE));
        assert!(rows[3].ends_with(WATCH_LINE));
        assert!(!rows[0].contains("GovRun") && !rows[MINI_FRAME_ROWS - 1].contains("GovRun"));
        // Stacked when the terminal is too narrow for bot plus tagline.
        let stacked: Vec<String> = banner_at(TEXT, "0.1.0", ColorMode::None, 60)
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(stacked.len(), MINI_FRAME_ROWS + 3);
        assert_eq!(stacked[MINI_FRAME_ROWS], "GovRun 0.1.0");
        assert_eq!(stacked[MINI_FRAME_ROWS + 2], WATCH_LINE);
    }

    #[test]
    fn banner_at_120_centres_text_beside_the_bot() {
        let b = banner_at(TEXT, "0.1.0", ColorMode::None, 120);
        let second = b.lines().nth(1).unwrap_or_default();
        let art = mini_frame(Mood::Idle, 0, ColorMode::None);
        assert_eq!(second, format!("{}  GovRun 0.1.0", art.rows[1]));
        assert_eq!(second.find("GovRun"), Some(MINI_FRAME_COLS + 2));
        let colored = banner_at(TEXT, "0.1.0", ColorMode::TrueColor, 120);
        let second = colored.lines().nth(1).unwrap_or_default();
        assert!(strip_ansi(second).ends_with("  GovRun 0.1.0"));
    }

    #[test]
    fn mini_frame_is_five_rows_by_fourteen_columns() {
        for mode in [ColorMode::None, ColorMode::Ansi256, ColorMode::TrueColor] {
            for mood in MOODS {
                for tick in 0..128 {
                    let f = mini_frame(mood, tick, mode);
                    assert_eq!(f.rows.len(), MINI_FRAME_ROWS);
                    for row in &f.rows {
                        assert_eq!(UnicodeWidthStr::width(strip_ansi(row).as_str()), 14);
                        if mode == ColorMode::None {
                            assert!(!row.contains('\x1b'));
                        }
                    }
                }
            }
        }
        assert_eq!((Size::Mini.rows(), Size::Mini.width()), (5, 14));
        assert_eq!(Size::Full.rows(), FRAME_ROWS);
    }

    fn cells_differ(a: u32, b: u32) -> usize {
        let (ca, cb) = (
            render(Mood::Idle, a, ColorMode::TrueColor, Scale::Welcome),
            render(Mood::Idle, b, ColorMode::TrueColor, Scale::Welcome),
        );
        ca.iter()
            .flatten()
            .zip(cb.iter().flatten())
            .filter(|(x, y)| x != y)
            .count()
    }

    #[test]
    fn mini_blink_is_visible() {
        assert!(cells_differ(22, 23) >= 2);
        assert!(cells_differ(46, 47) >= 2);
    }

    #[test]
    fn mini_left_and_right_holds_differ_from_centre() {
        // Centre hold, the eased move into the left look, the right hold.
        let (centre, moving, right) = (4, LOOK_HOLD + 4, 3 * LOOK_SEGMENT + 4);
        assert!(cells_differ(centre, moving) > 0);
        assert!(cells_differ(centre, right) > 0);
        assert!(cells_differ(moving, right) > 0);
    }

    #[test]
    fn mini_ansi256_uses_only_256_color_indices() {
        for mood in MOODS {
            for t in 0..128 {
                let all = mini_frame(mood, t, ColorMode::Ansi256).rows.join("");
                assert!(!all.contains("38;2;") && !all.contains("48;2;"));
                for part in all.split("\x1b[").skip(1) {
                    let code = part.split('m').next().unwrap_or_default();
                    if let Some(n) = code
                        .strip_prefix("38;5;")
                        .or_else(|| code.strip_prefix("48;5;"))
                    {
                        let n: u16 = n.parse().unwrap_or(0);
                        assert!((16..=255).contains(&n), "index {n}");
                    } else {
                        assert_eq!(code, "0");
                    }
                }
            }
        }
        // Mini greys land on the grey ramp or cube diagonal, never on the 0-15 system colors.
        assert!((232..=255).contains(&to_256((200, 200, 200))));
    }

    #[test]
    fn mini_eyes_are_bright_inside_a_dark_visor() {
        let cells = render(Mood::Idle, 0, ColorMode::TrueColor, Scale::Welcome);
        let near = |c: Rgb, t: Rgb| {
            c.0.abs_diff(t.0) <= 30 && c.1.abs_diff(t.1) <= 30 && c.2.abs_diff(t.2) <= 30
        };
        let eye_cells = cells
            .iter()
            .flatten()
            .filter(|c| {
                [c.fg, c.bg]
                    .into_iter()
                    .flatten()
                    .any(|x| near(x, EYE_BRIGHT))
            })
            .count();
        assert!(eye_cells >= 2, "{eye_cells} eye cells");
        let visor = cells
            .iter()
            .flatten()
            .filter(|c| {
                [c.fg, c.bg]
                    .into_iter()
                    .flatten()
                    .any(|x| near(x, VISOR_RGB))
            })
            .count();
        assert!(visor >= 4, "{visor} visor cells");
    }

    #[test]
    fn mini_plain_frame_keeps_o_eyes() {
        let rows = mini_frame(Mood::Idle, 0, ColorMode::None).rows;
        // Two eyes, two pixels wide each, inside the visor.
        assert!(
            rows.iter()
                .any(|r| r.contains("OO") && r.matches('O').count() == 4),
            "{rows:#?}"
        );
    }

    #[test]
    fn banner_with_keeps_the_text_layout() {
        let blocks = banner_at(TEXT, "0.1.0", ColorMode::None, 120);
        let with_blocks = banner_with(
            TEXT,
            "0.1.0",
            ColorMode::None,
            120,
            Some(Renderer::Blocks),
            true,
        );
        assert_eq!(blocks, with_blocks);
        // Image renderer: same text columns, bot box left blank for the image.
        let img = banner_with(
            TEXT,
            "0.1.0",
            ColorMode::None,
            120,
            Some(Renderer::Kitty),
            true,
        );
        let (prefix, text) = img.split_at(img.rfind("\x1b8").map_or(0, |i| i + 2));
        assert!(prefix.contains("\x1b_Ga=T,f=100"));
        for (a, b) in blocks.lines().zip(text.lines()) {
            assert_eq!(a.find("GovRun"), b.find("GovRun"));
            assert_eq!(a.find("a coding"), b.find("a coding"));
        }
        assert_eq!(blocks.split('\n').count(), text.split('\n').count());
        // Piped: never an image, falls back to blocks.
        let piped = banner_with(
            TEXT,
            "0.1.0",
            ColorMode::None,
            120,
            Some(Renderer::Kitty),
            false,
        );
        assert_eq!(piped, blocks);
        // Off: the three text lines only.
        let off = banner_with(TEXT, "0.1.0", ColorMode::None, 120, None, true);
        assert_eq!(off, format!("GovRun 0.1.0\n{TAGLINE}\n{WATCH_LINE}"));
    }

    #[test]
    fn mini_alert_is_still() {
        let first = mini_frame(Mood::Alert, 0, ColorMode::TrueColor);
        for t in 0..128 {
            assert_eq!(mini_frame(Mood::Alert, t, ColorMode::TrueColor), first);
        }
        assert_ne!(first, mini_frame(Mood::Idle, 0, ColorMode::TrueColor));
    }

    #[test]
    fn truecolor_idle_has_five_helmet_tones() {
        let all = frame(Mood::Idle, 0, ColorMode::TrueColor).rows.join("");
        let tones = [
            HIGHLIGHT_RGB,
            LIGHT_RGB,
            BASE_RGB,
            SHADE_RGB,
            DEEP_RGB,
            EDGE_RGB,
        ];
        let present = tones
            .iter()
            .filter(|c| all.contains(&format!("2;{};{};{}m", c.0, c.1, c.2)))
            .count();
        assert!(present >= 5, "only {present} helmet tones");
    }

    #[test]
    fn banner_with_color_uses_teal_name() {
        assert!(banner(TEXT, "0.1.0", ColorMode::Ansi256).contains("\x1b[1mGovRun 0.1.0"));
    }
}
