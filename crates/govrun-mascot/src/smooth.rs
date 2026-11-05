//! The supersampled Guardian: procedural art downsampled to block cells.
//!
//! The bot is described as shapes in canvas units (an ellipse head lit from
//! the top left, a rounded-rectangle visor and elliptical eyes),
//! sampled 4x4 times per quadrant of every cell. Each quadrant takes the mean
//! of its samples, with uncovered samples counted as a dark rim tone, so
//! outlines come out as soft tonal steps instead of hard stairs. Each cell
//! then picks the glyph and colour pair that best fits its four quadrants in
//! the terminal's palette: quadrant blocks in 256 and true colour, quadrant
//! blocks plus shade glyphs in 16 colours and without colour.

use crate::{
    CANVAS_HEIGHT, CANVAS_WIDTH, ColorMode, DEEP_RGB, EDGE_RGB, Eyes, Frame, HIGHLIGHT_RGB,
    LIGHT_RGB, Mood, POD_RGB, Pose, REFLECT_RGB, Rgb, SHADE_RGB, VISOR_RGB, pose, quad_glyph,
};

/// The palette a rendering is quantised to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDepth {
    /// 24-bit colour: the blended RGB as is.
    TrueColor,
    /// xterm 256 colours: the grey ramp plus one accent for the eyes.
    Ansi256,
    /// The 16 system colours: black, bright black, white, bright white and
    /// one accent, dithered with shade glyphs.
    Ansi16,
    /// No colour (`NO_COLOR`): no escapes, and the cell's glyph alone
    /// carries the picture. With [`GlyphSet::Quadrants`] or
    /// [`GlyphSet::HalfBlocks`] that is Unicode blocks and shades; with
    /// [`GlyphSet::Ascii`] it is plain ASCII (what `mini_frame` returns for
    /// [`ColorMode::None`]).
    Mono,
}

/// Which glyphs a terminal can draw the Guardian with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphSet {
    /// The 16 quadrant blocks plus ░▒▓: 2x2 pixels per cell. Menlo, SF
    /// Mono, Cascadia, Consolas and DejaVu Sans Mono all have them.
    Quadrants,
    /// Half blocks ▀ ▄ █ plus ░▒▓ only: 1x2 pixels per cell, for the Linux
    /// console font (CP437-like, no quadrants).
    HalfBlocks,
    /// Printable ASCII only: `O` for eyes and a brightness ramp, for legacy
    /// consoles and raster fonts.
    Ascii,
}

impl GlyphSet {
    /// The glyph set for a terminal described by `env` lookups, where `vt`
    /// says whether it interprets ANSI escapes (false on a legacy Windows
    /// console).
    ///
    /// `GOVRUN_GLYPHS=ascii` wins whatever the terminal is; `quadrants` or
    /// `half` decide where the terminal draws more than ASCII. Otherwise:
    /// ASCII without VT support or for `TERM=dumb`; quadrants
    /// only where the terminal draws block elements itself, so adjacent
    /// cells tile without seams ([`draws_blocks_natively`]); half blocks
    /// everywhere else, including the Linux console, macOS Terminal and
    /// iTerm2, which take block glyphs from the font and leave hairline
    /// gaps between quadrant cells that turn shading into a mesh.
    pub fn detect_from(env: &dyn Fn(&str) -> Option<String>, vt: bool) -> GlyphSet {
        let asked = env("GOVRUN_GLYPHS").map(|v| v.trim().to_ascii_lowercase());
        // An explicit `ascii` wins whatever the terminal is.
        if asked.as_deref() == Some("ascii") {
            return GlyphSet::Ascii;
        }
        let term = env("TERM").unwrap_or_default();
        if !vt || term == "dumb" {
            return GlyphSet::Ascii;
        }
        match asked.as_deref() {
            Some("quadrants" | "quad") => return GlyphSet::Quadrants,
            Some("half" | "halfblocks" | "half-blocks") => return GlyphSet::HalfBlocks,
            _ => {}
        }
        if draws_blocks_natively(env) {
            GlyphSet::Quadrants
        } else {
            GlyphSet::HalfBlocks
        }
    }

    /// [`GlyphSet::detect_from`] for this process's environment and stdout.
    pub fn detect() -> GlyphSet {
        GlyphSet::detect_from(&|k| std::env::var(k).ok(), crate::ansi_supported())
    }
}

/// Whether the terminal renders block elements (U+2580..U+259F) itself
/// instead of taking them from the font: kitty, WezTerm, Ghostty, Alacritty
/// and Windows Terminal do, so quadrant cells tile edge to edge.
pub fn draws_blocks_natively(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let term = env("TERM").unwrap_or_default().to_ascii_lowercase();
    let program = env("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
    term.contains("kitty")
        || term.contains("ghostty")
        || term.contains("alacritty")
        || program.contains("wezterm")
        || program.contains("ghostty")
        || program.contains("alacritty")
        || env("KITTY_WINDOW_ID").is_some()
        || env("WEZTERM_PANE").is_some()
        || env("GHOSTTY_RESOURCES_DIR").is_some()
        || env("WT_SESSION").is_some()
}

impl From<ColorMode> for ColorDepth {
    fn from(mode: ColorMode) -> ColorDepth {
        match mode {
            ColorMode::None => ColorDepth::Mono,
            ColorMode::Ansi256 => ColorDepth::Ansi256,
            ColorMode::TrueColor => ColorDepth::TrueColor,
        }
    }
}

/// Rows of the compact (3-row) Guardian.
pub const COMPACT_FRAME_ROWS: usize = 3;
/// Columns of the compact (3-row) Guardian.
pub const COMPACT_FRAME_COLS: usize = 7;

/// Rows of the large (10-row) Guardian.
pub const LARGE_FRAME_ROWS: usize = 10;
/// Columns of the large (10-row) Guardian.
pub const LARGE_FRAME_COLS: usize = crate::ICON_COLS * 2;

/// Which cell grid the supersampled Guardian is drawn into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    /// 14 columns by 6 rows: the welcome screen and banner.
    Welcome,
    /// 7 columns by 3 rows: tight rows such as a pane header.
    Compact,
    /// 28 columns by 10 rows: the flat icon doubled, for the welcome
    /// screen on a roomy terminal.
    Large,
}

impl Scale {
    /// Frame height in terminal rows.
    pub fn rows(self) -> usize {
        match self {
            Scale::Welcome => crate::MINI_FRAME_ROWS,
            Scale::Compact => COMPACT_FRAME_ROWS,
            Scale::Large => LARGE_FRAME_ROWS,
        }
    }

    /// Frame width in terminal columns.
    pub fn cols(self) -> usize {
        match self {
            Scale::Welcome => crate::MINI_FRAME_COLS,
            Scale::Compact => COMPACT_FRAME_COLS,
            Scale::Large => LARGE_FRAME_COLS,
        }
    }
}

/// One rendered terminal cell. `fg` and `bg` are `None` for the terminal's
/// default colours; both are always `None` in [`ColorDepth::Mono`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub glyph: char,
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
}

impl Cell {
    const BLANK: Cell = Cell {
        glyph: ' ',
        fg: None,
        bg: None,
    };
}

/// Every glyph a rendering may contain.
pub const GLYPHS: [char; 19] = [
    ' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█', '░', '▒', '▓',
];

/// Shade glyphs and the share of the cell each one inks.
const SHADES: [(char, f32); 3] = [('░', 0.25), ('▒', 0.5), ('▓', 0.75)];

/// Error added to a shade glyph in the 16-colour fit, so dithering is used
/// only where it clearly beats a flat block (about 18 levels per quadrant).
const SHADE_PENALTY: f32 = 4.0 * 3.0 * 18.0 * 18.0;

/// Samples per quadrant along each axis: every cell is sampled 8x8.
const SUB: usize = 4;
/// Share of a quadrant that must be covered for it to be drawn.
const MIN_COVERAGE: f32 = 0.4;
/// Share of a quadrant that must be eye for it to count as eye.
const EYE_SHARE: f32 = 0.25;
/// What uncovered samples blend towards at the outline: a dark neutral that
/// reads as a soft rim on dark and light terminals alike.
const RIM: V3 = [44.0, 48.0, 56.0];

pub(crate) type V3 = [f32; 3];

pub(crate) fn v3(c: Rgb) -> V3 {
    [c.0 as f32, c.1 as f32, c.2 as f32]
}

pub(crate) fn to_rgb(c: V3) -> Rgb {
    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (q(c[0]), q(c[1]), q(c[2]))
}

fn lerp(a: V3, b: V3, t: f32) -> V3 {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn err2(a: V3, b: V3) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

fn luma(c: V3) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Which part of the bot a sample hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Shell,
    Visor,
    Eye,
}

/// The pose in canvas units, with the eye size for the target scale.
struct Scene {
    /// Head centre.
    cx: f32,
    cy: f32,
    /// Eye offset inside the visor.
    gx: f32,
    gy: f32,
    eyes: Eyes,
    eye: V3,
    /// Eye half width and half height.
    erx: f32,
    ery: f32,
    /// Visor half width and half height.
    vhw: f32,
    vhh: f32,
}

/// Ear pods: centre offset from the head's centre, half sizes, and the
/// normalised radius from which the pod takes its rim tone.
const POD_DX: f32 = 23.0;
const POD_DY: f32 = 1.5;
const POD_RX: f32 = 3.2;
const POD_RY: f32 = 6.2;
const POD_RIM_FROM: f32 = 0.6;
const HEAD_RX: f32 = 21.5;
const HEAD_RY: f32 = 20.0;
const VISOR_R: f32 = 5.0;
const EYE_DX: f32 = 6.0;

impl Scene {
    fn new(p: &Pose, scale: Scale) -> Scene {
        // The compact grid has quadrants 4 by 8 canvas units, so its eyes
        // are drawn larger to keep a full quadrant each.
        // The large grid's quadrants are finer than the welcome grid's, so
        // it keeps the welcome proportions.
        let (erx, ery, vhw, vhh) = match scale {
            Scale::Welcome | Scale::Large => (2.0, 3.0, 14.0, 7.0),
            Scale::Compact => (2.6, 4.2, 16.0, 8.0),
        };
        Scene {
            cx: CANVAS_WIDTH as f32 / 2.0 + p.head.0,
            cy: CANVAS_HEIGHT as f32 / 2.0 + p.head.1,
            gx: p.glance.0,
            gy: p.glance.1,
            eyes: p.eyes,
            eye: v3(p.eye_rgb),
            erx,
            ery,
            vhw,
            vhh,
        }
    }

    /// Signed distance to the visor's rounded rectangle (negative inside).
    fn visor_sdf(&self, x: f32, y: f32) -> f32 {
        let qx = (x - self.cx).abs() - (self.vhw - VISOR_R);
        let qy = (y - self.cy).abs() - (self.vhh - VISOR_R);
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        outside + qx.max(qy).min(0.0) - VISOR_R
    }

    /// True when (x, y) is on one of the two eyes.
    fn on_eye(&self, x: f32, y: f32) -> bool {
        [-EYE_DX, EYE_DX].iter().any(|&dx| {
            let ex = self.cx + dx + self.gx;
            let ey = self.cy + self.gy;
            let (u, v) = (x - ex, y - ey);
            match self.eyes {
                Eyes::Open => (u / self.erx).powi(2) + (v / self.ery).powi(2) <= 1.0,
                Eyes::Wide => (u / self.erx).powi(2) + (v / (self.ery + 1.0)).powi(2) <= 1.0,
                Eyes::Smile => {
                    // A `^` arc: two thick strokes meeting above the eye centre.
                    let peak = -self.ery * 0.8;
                    let foot = self.ery * 0.2;
                    let reach = self.erx * 1.7;
                    if u.abs() > reach + 0.8 {
                        return false;
                    }
                    let line = peak + (foot - peak) * (u.abs() / reach).min(1.0);
                    (v - line).abs() <= 0.9
                }
                Eyes::Closed => false,
            }
        })
    }

    /// True when (x, y) is on a closed eyelid.
    fn on_lid(&self, x: f32, y: f32) -> bool {
        self.eyes == Eyes::Closed
            && [-EYE_DX, EYE_DX].iter().any(|&dx| {
                let u = x - (self.cx + dx + self.gx);
                let v = y - (self.cy + self.gy);
                let line = self.ery * 0.6 - 0.15 * u * u;
                u.abs() <= self.erx + 0.4 && (v - line).abs() <= 0.8
            })
    }

    /// The colour and part at (x, y), or `None` off the bot.
    fn sample(&self, x: f32, y: f32) -> Option<(V3, Part)> {
        let (dx, dy) = (x - self.cx, y - self.cy);
        let (nx, ny) = (dx / HEAD_RX, dy / HEAD_RY);
        let r2 = nx * nx + ny * ny;
        if r2 <= 1.0 {
            let sdf = self.visor_sdf(x, y);
            if sdf <= 0.0 {
                if self.on_eye(x, y) {
                    return Some((self.eye, Part::Eye));
                }
                if self.on_lid(x, y) {
                    return Some((lerp(v3(VISOR_RGB), self.eye, 0.8), Part::Visor));
                }
                // A thin reflection arc inside the top-left corner.
                let depth = -sdf;
                if (1.0..=2.0).contains(&depth) && dx + 1.6 * dy < -13.0 {
                    return Some((v3(REFLECT_RGB), Part::Visor));
                }
                return Some((v3(VISOR_RGB), Part::Visor));
            }
            return Some((shell(nx, ny, r2), Part::Shell));
        }
        // The ear pods: two flat ellipses on the sides, a little below the
        // centre line, behind the head.
        let pod_dx = dx.abs() - POD_DX;
        let pod_dy = dy - POD_DY;
        let pr = (pod_dx / POD_RX).powi(2) + (pod_dy / POD_RY).powi(2);
        if pr <= 1.0 {
            let tone = if pr > POD_RIM_FROM {
                v3(SHADE_RGB)
            } else {
                v3(POD_RGB)
            };
            return Some((tone, Part::Shell));
        }
        None
    }
}

/// The helmet's colour at normalised ellipse position (nx, ny): a sphere
/// lit from the top left, with a soft specular spot and a darker rim.
fn shell(nx: f32, ny: f32, r2: f32) -> V3 {
    let nz = (1.0 - r2).max(0.0).sqrt();
    let l = [-0.5f32, -0.62, 0.6];
    let ll = (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
    let d = ((nx * l[0] + ny * l[1] + nz * l[2]) / ll).clamp(0.0, 1.0);
    // Cel shading: three flat bands instead of a gradient, so a cell never
    // lands between two tones and the sphere reads as a drawn icon rather
    // than a dithered photograph.
    let base = if d < SHADE_DEEP_BELOW {
        v3(DEEP_RGB)
    } else if d < SHADE_MID_BELOW {
        lerp(v3(DEEP_RGB), v3(LIGHT_RGB), 0.4)
    } else if d < SHADE_LIGHT_FROM {
        lerp(v3(DEEP_RGB), v3(LIGHT_RGB), 0.75)
    } else {
        v3(LIGHT_RGB)
    };
    // Half vector between the light and the viewer (0, 0, 1).
    let h = [l[0] / ll, l[1] / ll, l[2] / ll + 1.0];
    let hl = (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt();
    let s = ((nx * h[0] + ny * h[1] + nz * h[2]) / hl).max(0.0).powi(24);
    // A highlight with a bright core and a softer ring, and a rim that
    // darkens in two steps: flat tones, no gradients, but no hard jumps.
    let r = r2.sqrt();
    if r > RIM_FROM {
        v3(EDGE_RGB)
    } else if r > RIM_SOFT_FROM {
        lerp(base, v3(EDGE_RGB), 0.5)
    } else if s > HIGHLIGHT_CORE {
        v3(HIGHLIGHT_RGB)
    } else if s > HIGHLIGHT_RING {
        lerp(base, v3(HIGHLIGHT_RGB), 0.5)
    } else {
        base
    }
}

/// Cel-shading bands on the light term: deep below `SHADE_DEEP_BELOW`,
/// two mid tones up to `SHADE_LIGHT_FROM`, the light tone above.
const SHADE_DEEP_BELOW: f32 = 0.3;
const SHADE_MID_BELOW: f32 = 0.55;
const SHADE_LIGHT_FROM: f32 = 0.78;
/// Specular terms for the highlight's bright core and its softer ring.
const HIGHLIGHT_CORE: f32 = 0.5;
const HIGHLIGHT_RING: f32 = 0.18;
/// Normalised radii where the rim darkens by half, then fully.
const RIM_SOFT_FROM: f32 = 0.84;
const RIM_FROM: f32 = 0.92;

/// One quadrant after supersampling: `None` when mostly uncovered.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Quad {
    rgb: Option<V3>,
    eye: bool,
    /// Share of the quadrant inked without colour: shell and eyes ink, the
    /// visor and the background do not.
    ink: f32,
}

/// Everything in a pose that changes the picture: the cache key.
type PoseKey = (u8, Rgb, (i32, i32), (i32, i32));

fn pose_key(p: &Pose) -> PoseKey {
    let eyes = match p.eyes {
        Eyes::Open => 0,
        Eyes::Closed => 1,
        Eyes::Wide => 2,
        Eyes::Smile => 3,
    };
    // Offsets keyed to a tenth of a canvas unit: finer motion than that
    // does not change a cell.
    let q = |v: (f32, f32)| ((v.0 * 10.0).round() as i32, (v.1 * 10.0).round() as i32);
    (eyes, p.eye_rgb, q(p.head), q(p.glance))
}

type Quads = Vec<Vec<[Quad; 4]>>;

/// A rendered frame's cache key.
type CellKey = (Scale, ColorDepth, GlyphSet, PoseKey);

/// Recently rendered frames. The animation holds most poses for many
/// ticks, so a redraw without a pose change is a clone, not a render.
struct Cache {
    quads: Vec<((Scale, PoseKey), Quads)>,
    cells: Vec<(CellKey, Vec<Vec<Cell>>)>,
}

/// Entries kept per kind: three scales, a few depths and a blink or glance.
const CACHE_ENTRIES: usize = 64;

static CACHE: std::sync::Mutex<Cache> = std::sync::Mutex::new(Cache {
    quads: Vec::new(),
    cells: Vec::new(),
});

/// Looks `key` up in `list`, else computes, stores (evicting the oldest)
/// and returns it. A poisoned lock only costs the cache, never the frame.
fn cached<K: PartialEq + Copy, V: Clone>(
    list: fn(&mut Cache) -> &mut Vec<(K, V)>,
    key: K,
    make: impl FnOnce() -> V,
) -> V {
    if let Ok(mut c) = CACHE.lock()
        && let Some((_, v)) = list(&mut c).iter().find(|(k, _)| *k == key)
    {
        return v.clone();
    }
    let v = make();
    if let Ok(mut c) = CACHE.lock() {
        let l = list(&mut c);
        if l.len() >= CACHE_ENTRIES {
            l.remove(0);
        }
        l.push((key, v.clone()));
    }
    v
}

/// The four quadrants (top-left, top-right, bottom-left, bottom-right) of
/// every cell for pose `p`, row by row. Cached.
fn quads(p: &Pose, scale: Scale) -> Quads {
    cached(
        |c| &mut c.quads,
        (scale, pose_key(p)),
        || sample_quads(p, scale),
    )
}

fn sample_quads(p: &Pose, scale: Scale) -> Quads {
    let scene = Scene::new(p, scale);
    let (cols, rows) = (scale.cols(), scale.rows());
    // Rows span the canvas height; a quadrant is half as wide as it is
    // tall (a 1:2 cell), and the columns are centred on the canvas. The
    // welcome and compact grids tile the canvas exactly (`x0` is 0); the
    // large grid spans 57.6 units, a little past the canvas's spare
    // columns, where nothing is drawn.
    let qh = CANVAS_HEIGHT as f32 / (rows * 2) as f32;
    let qw = qh / 2.0;
    let x0 = (CANVAS_WIDTH as f32 - (cols * 2) as f32 * qw) / 2.0;
    let n = (SUB * SUB) as f32;
    let quad = |qx: usize, qy: usize| -> Quad {
        let (mut cov, mut eyes, mut ink) = (0usize, 0usize, 0f32);
        let (mut all, mut eye, mut rest) = ([0f32; 3], [0f32; 3], [0f32; 3]);
        for sy in 0..SUB {
            for sx in 0..SUB {
                let x = x0 + (qx as f32 + (sx as f32 + 0.5) / SUB as f32) * qw;
                let y = (qy as f32 + (sy as f32 + 0.5) / SUB as f32) * qh;
                let Some((c, part)) = scene.sample(x, y) else {
                    continue;
                };
                cov += 1;
                ink += match part {
                    Part::Eye => 1.0,
                    Part::Visor => 0.0,
                    // A hint of the sphere's shading: the lit side inks fully.
                    Part::Shell => 0.55 + 0.45 * luma(c) / 255.0,
                };
                let bucket = if part == Part::Eye {
                    eyes += 1;
                    &mut eye
                } else {
                    &mut rest
                };
                for i in 0..3 {
                    all[i] += c[i];
                    bucket[i] += c[i];
                }
            }
        }
        let coverage = cov as f32 / n;
        let ink = ink / n;
        if coverage < MIN_COVERAGE {
            return Quad {
                rgb: None,
                eye: false,
                ink,
            };
        }
        let eye_share = eyes as f32 / n;
        if eye_share >= EYE_SHARE {
            // Eyes stay bright: boosted towards the pure eye colour.
            let mean_eye = eye.map(|v| v / eyes as f32);
            let others = cov - eyes;
            let mean_rest = if others == 0 {
                mean_eye
            } else {
                rest.map(|v| v / others as f32)
            };
            return Quad {
                rgb: Some(lerp(mean_rest, mean_eye, eye_share * 2.5)),
                eye: true,
                ink: 1.0,
            };
        }
        // Uncovered samples count as the rim tone: the outline is
        // anti-aliased over the edge quadrant instead of stepping.
        let missing = n - cov as f32;
        let rgb = [0, 1, 2].map(|i| (all[i] + missing * RIM[i]) / n);
        Quad {
            rgb: Some(rgb),
            eye: false,
            ink,
        }
    };
    (0..rows)
        .map(|cy| {
            (0..cols)
                .map(|cx| {
                    [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| quad(cx * 2 + dx, cy * 2 + dy))
                })
                .collect()
        })
        .collect()
}

/// A quantisation palette: colours, and the accent eye quadrants snap to.
pub(crate) struct Palette {
    pub(crate) colors: Vec<V3>,
    pub(crate) accent: V3,
}

/// The 12 chromatic system colours (xterm defaults) with their SGR codes.
const ANSI16_CHROMA: [(Rgb, u8); 12] = [
    ((205, 0, 0), 31),
    ((0, 205, 0), 32),
    ((205, 205, 0), 33),
    ((0, 0, 238), 34),
    ((205, 0, 205), 35),
    ((0, 205, 205), 36),
    ((255, 0, 0), 91),
    ((0, 255, 0), 92),
    ((255, 255, 0), 93),
    ((92, 92, 255), 94),
    ((255, 0, 255), 95),
    ((0, 255, 255), 96),
];

/// The system greys the 16-colour Guardian is drawn in, with SGR codes.
/// The RGB values approximate xterm's defaults (bright black 127, white
/// 229 there); every terminal theme differs, so they only steer the fit.
const ANSI16_GREYS: [(Rgb, u8); 4] = [
    ((0, 0, 0), 30),
    ((128, 128, 128), 90),
    ((192, 192, 192), 37),
    ((255, 255, 255), 97),
];

/// The system colour closest in hue to `c` (cosine of the colour minus its
/// grey), then in brightness: the eye colour's stand-in in 16 colours.
fn accent_16(c: V3) -> V3 {
    let chroma = |x: V3| {
        let m = (x[0] + x[1] + x[2]) / 3.0;
        let v = [x[0] - m, x[1] - m, x[2] - m];
        let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-3);
        v.map(|k| k / n)
    };
    let want = chroma(c);
    let score = |x: V3| {
        let h = chroma(x);
        let cos = want[0] * h[0] + want[1] * h[1] + want[2] * h[2];
        // Hue first (to 1/1000), then the nearer brightness.
        ((1.0 - cos) * 1000.0).round() * 1000.0 + (luma(x) - luma(c)).abs()
    };
    ANSI16_CHROMA
        .iter()
        .map(|(x, _)| v3(*x))
        .min_by(|a, b| score(*a).total_cmp(&score(*b)))
        .unwrap_or(c)
}

/// The xterm grey levels: black, the 24-step ramp and white.
fn grey_levels() -> impl Iterator<Item = u8> {
    std::iter::once(0)
        .chain((0..24).map(|k| 8 + 10 * k))
        .chain(std::iter::once(255))
}

pub(crate) fn palette(depth: ColorDepth, eye: Rgb) -> Option<Palette> {
    match depth {
        ColorDepth::TrueColor | ColorDepth::Mono => None,
        ColorDepth::Ansi256 => {
            let cube = crate::CUBE_LEVELS;
            let snap = |v: u8| {
                cube.iter()
                    .copied()
                    .min_by_key(|&l| (l as i32 - v as i32).abs())
                    .unwrap_or(0)
            };
            let accent = v3((snap(eye.0), snap(eye.1), snap(eye.2)));
            let mut colors: Vec<V3> = grey_levels().map(|g| v3((g, g, g))).collect();
            colors.push(accent);
            Some(Palette { colors, accent })
        }
        ColorDepth::Ansi16 => {
            let accent = accent_16(v3(eye));
            let mut colors: Vec<V3> = ANSI16_GREYS.iter().map(|(c, _)| v3(*c)).collect();
            colors.push(accent);
            Some(Palette { colors, accent })
        }
    }
}

/// The best single palette colour for `targets` (all drawn in one colour).
pub(crate) fn best_one(pal: Option<&Palette>, targets: &[V3]) -> V3 {
    let k = targets.len().max(1) as f32;
    let mean = targets
        .iter()
        .fold([0f32; 3], |a, c| [a[0] + c[0], a[1] + c[1], a[2] + c[2]])
        .map(|v| v / k);
    match pal {
        None => mean,
        Some(p) => p
            .colors
            .iter()
            .map(|&c| (targets.iter().map(|t| err2(*t, c)).sum::<f32>(), c))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(mean, |(_, c)| c),
    }
}

/// Up to four colours without a heap allocation.
struct Group {
    items: [V3; 4],
    len: usize,
}

impl Group {
    fn of(c: &[V3; 4], pick: impl Fn(usize) -> bool) -> Group {
        let mut g = Group {
            items: [[0.0; 3]; 4],
            len: 0,
        };
        for (i, x) in c.iter().enumerate() {
            if pick(i) {
                g.items[g.len] = *x;
                g.len += 1;
            }
        }
        g
    }

    fn as_slice(&self) -> &[V3] {
        &self.items[..self.len]
    }
}

/// Two-colour masks each glyph set may use, top-left quadrant in the
/// foreground; 15 (one colour) first so ties go to the full block.
const QUAD_MASKS: [u8; 8] = [15, 14, 13, 12, 11, 10, 9, 8];
const HALF_MASKS: [u8; 2] = [15, 12];

/// Mask bits in quadrant order: top-left 8, top-right 4, bottom-left 2, bottom-right 1.
fn mask_bools(m: u8) -> [bool; 4] {
    [m & 8 != 0, m & 4 != 0, m & 2 != 0, m & 1 != 0]
}

/// Fits one cell in a colour palette (or true colour when `pal` is `None`).
fn fit_color(q: [Quad; 4], pal: Option<&Palette>, masks: &[u8]) -> Cell {
    // Eye quadrants aim for the accent, so the eyes keep their hue.
    let target = |x: &Quad| match (x.rgb, pal) {
        (Some(_), Some(p)) if x.eye => Some(p.accent),
        (c, _) => c,
    };
    let t: [Option<V3>; 4] = [target(&q[0]), target(&q[1]), target(&q[2]), target(&q[3])];
    if t.iter().all(Option::is_none) {
        return Cell::BLANK;
    }
    if t.iter().any(Option::is_none) {
        // Uncovered quadrants show the terminal background.
        let c = t.map(|c| c.unwrap_or(RIM));
        let opaque = Group::of(&c, |i| t[i].is_some());
        let mask = t.map(|c| c.is_some());
        return Cell {
            glyph: quad_glyph(mask),
            fg: Some(to_rgb(best_one(pal, opaque.as_slice()))),
            bg: None,
        };
    }
    let c = t.map(|c| c.unwrap_or(RIM));
    let mut best: Option<(f32, Cell)> = None;
    let mut consider = |e: f32, cell: Cell| {
        if best.is_none_or(|(be, _)| e < be) {
            best = Some((e, cell));
        }
    };
    // Masks 8..=15 hold the top-left quadrant in the foreground; 15 is one colour.
    for &m in masks {
        let mask = mask_bools(m);
        let (a, b) = (Group::of(&c, |i| mask[i]), Group::of(&c, |i| !mask[i]));
        let f = best_one(pal, a.as_slice());
        let bg = if b.len == 0 {
            f
        } else {
            best_one(pal, b.as_slice())
        };
        let (fr, br) = (to_rgb(f), to_rgb(bg));
        let e: f32 = (0..4)
            .map(|i| err2(c[i], if mask[i] { v3(fr) } else { v3(br) }))
            .sum();
        let cell = if fr == br {
            Cell {
                glyph: '█',
                fg: Some(fr),
                bg: None,
            }
        } else {
            Cell {
                glyph: quad_glyph(mask),
                fg: Some(fr),
                bg: Some(br),
            }
        };
        consider(e, cell);
    }
    // Small palettes dither flat cells with shade glyphs.
    if let Some(p) = pal.filter(|p| p.colors.len() <= 8) {
        for &(glyph, a) in &SHADES {
            for &f in &p.colors {
                for &b in &p.colors {
                    // Dither only between neighbouring greys: a shade over
                    // a far-apart pair (or the accent) reads as noise.
                    let grey = |x: V3| x[0] == x[1] && x[1] == x[2];
                    if f == b || !grey(f) || !grey(b) || (f[0] - b[0]).abs() > 130.0 {
                        continue;
                    }
                    let mix = lerp(b, f, a);
                    let e: f32 = c.iter().map(|x| err2(*x, mix)).sum::<f32>() + SHADE_PENALTY;
                    consider(
                        e,
                        Cell {
                            glyph,
                            fg: Some(to_rgb(f)),
                            bg: Some(to_rgb(b)),
                        },
                    );
                }
            }
        }
    }
    best.map_or(Cell::BLANK, |(_, cell)| cell)
}

/// Fits one cell with glyph shapes alone.
fn fit_mono(q: [Quad; 4], half: bool) -> Cell {
    let t = q.map(|x| x.ink);
    let mut best = (f32::MAX, ' ');
    for m in 0u8..=15 {
        if half && ![0, 3, 12, 15].contains(&m) {
            continue;
        }
        let mask = mask_bools(m);
        let e: f32 = (0..4)
            .map(|i| (t[i] - if mask[i] { 1.0 } else { 0.0 }).powi(2))
            .sum();
        if e < best.0 {
            best = (e, quad_glyph(mask));
        }
    }
    for &(glyph, a) in &SHADES {
        let e: f32 = t.iter().map(|x| (x - a).powi(2)).sum();
        if e < best.0 {
            best = (e, glyph);
        }
    }
    Cell {
        glyph: best.1,
        fg: None,
        bg: None,
    }
}

/// Renders the supersampled Guardian for `mood` at `tick` as cells, rows
/// top to bottom, quantised to `depth` (a [`ColorMode`] converts), in
/// [`GlyphSet::Quadrants`]. Pure; repeated poses come from a cache.
pub fn render(mood: Mood, tick: u32, depth: impl Into<ColorDepth>, scale: Scale) -> Vec<Vec<Cell>> {
    render_with(mood, tick, depth, scale, GlyphSet::Quadrants)
}

/// [`render`] in an explicit glyph set. Every set fills the same
/// `scale.rows()` by `scale.cols()` grid.
pub fn render_with(
    mood: Mood,
    tick: u32,
    depth: impl Into<ColorDepth>,
    scale: Scale,
    glyphs: GlyphSet,
) -> Vec<Vec<Cell>> {
    let depth = depth.into();
    let p = pose(mood, tick);
    cached(
        |c| &mut c.cells,
        (scale, depth, glyphs, pose_key(&p)),
        || match scale {
            // The welcome scales draw the flat icon; only the compact
            // strip still samples the shaded sphere.
            Scale::Welcome => padded(crate::icon::icon_cells(&p, depth, glyphs, 1), scale),
            Scale::Large => padded(crate::icon::icon_cells(&p, depth, glyphs, 2), scale),
            Scale::Compact => fit_all(&p, depth, scale, glyphs),
        },
    )
}

/// `cells` padded with blank cells to `scale`'s grid (never cropped:
/// the icon's grids fit exactly or are shorter).
fn padded(mut cells: Vec<Vec<Cell>>, scale: Scale) -> Vec<Vec<Cell>> {
    let (cols, rows) = (scale.cols(), scale.rows());
    for row in cells.iter_mut() {
        row.resize(cols, Cell::BLANK);
    }
    while cells.len() < rows {
        cells.push(vec![Cell::BLANK; cols]);
    }
    cells
}

fn fit_all(p: &Pose, depth: ColorDepth, scale: Scale, glyphs: GlyphSet) -> Vec<Vec<Cell>> {
    let pal = palette(depth, p.eye_rgb);
    quads(p, scale)
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|q| match glyphs {
                    GlyphSet::Ascii => ascii_cell(q, depth, pal.as_ref()),
                    GlyphSet::HalfBlocks => {
                        let (top, bottom) = (merge(q[0], q[1]), merge(q[2], q[3]));
                        let q = [top, top, bottom, bottom];
                        match depth {
                            ColorDepth::Mono => fit_mono(q, true),
                            _ => fit_color(q, pal.as_ref(), &HALF_MASKS),
                        }
                    }
                    GlyphSet::Quadrants => match depth {
                        ColorDepth::Mono => fit_mono(q, false),
                        _ => fit_color(q, pal.as_ref(), &QUAD_MASKS),
                    },
                })
                .collect()
        })
        .collect()
}

/// Two side-by-side quadrants as one half-block pixel: opaque when either
/// is, the mean of the opaque ones, eye when either is.
fn merge(a: Quad, b: Quad) -> Quad {
    let rgb = match (a.rgb, b.rgb) {
        (Some(x), Some(y)) => Some(lerp(x, y, 0.5)),
        (x, y) => x.or(y),
    };
    Quad {
        rgb,
        eye: a.eye || b.eye,
        ink: (a.ink + b.ink) / 2.0,
    }
}

const ASCII_RAMP: [char; 6] = [' ', '.', ':', '+', '#', '@'];

/// One ASCII cell: `O` for eyes, a brightness ramp elsewhere, coloured in
/// the cell's best single colour when there is colour.
fn ascii_cell(q: [Quad; 4], depth: ColorDepth, pal: Option<&Palette>) -> Cell {
    let eye = q.iter().any(|x| x.eye);
    let glyph = if eye {
        'O'
    } else {
        let lum = q.iter().map(|x| x.rgb.map_or(0.0, luma)).sum::<f32>() / 4.0;
        ASCII_RAMP[((lum / 256.0 * ASCII_RAMP.len() as f32) as usize).min(5)]
    };
    if glyph == ' ' || depth == ColorDepth::Mono {
        return Cell {
            glyph,
            fg: None,
            bg: None,
        };
    }
    let c = q.map(|x| match (x.rgb, pal) {
        (Some(_), Some(p)) if x.eye => p.accent,
        (c, _) => c.unwrap_or(RIM),
    });
    let fg = if eye {
        Group::of(&c, |i| q[i].eye)
    } else {
        Group::of(&c, |i| q[i].rgb.is_some())
    };
    Cell {
        glyph,
        fg: Some(to_rgb(best_one(pal, fg.as_slice()))),
        bg: None,
    }
}

/// xterm 256 index for a palette colour (grey ramp or cube).
fn index_256(c: Rgb) -> u8 {
    crate::nearest256(c)
}

/// SGR foreground code for a 16-colour palette entry.
fn code_16(c: Rgb) -> u8 {
    ANSI16_GREYS
        .iter()
        .chain(ANSI16_CHROMA.iter())
        .min_by_key(|(p, _)| crate::dist2(*p, c))
        .map_or(37, |(_, code)| *code)
}

/// Appends the SGR escape for colour `c` (background when `background`).
fn sgr(out: &mut String, depth: ColorDepth, c: Rgb, background: bool) {
    use std::fmt::Write as _;
    let k = if background { 48 } else { 38 };
    // Writing into a String cannot fail.
    let _ = match depth {
        ColorDepth::TrueColor => write!(out, "\x1b[{k};2;{};{};{}m", c.0, c.1, c.2),
        ColorDepth::Ansi256 => write!(out, "\x1b[{k};5;{}m", index_256(c)),
        ColorDepth::Ansi16 => write!(
            out,
            "\x1b[{}m",
            code_16(c) + if background { 10 } else { 0 }
        ),
        ColorDepth::Mono => Ok(()),
    };
}

/// Writes cells as terminal rows: SGR escapes per cell and a reset at each
/// row end in colour, bare glyphs in [`ColorDepth::Mono`].
pub fn cells_to_rows(cells: &[Vec<Cell>], depth: ColorDepth) -> Vec<String> {
    cells
        .iter()
        .map(|row| {
            let mut out = String::new();
            for c in row {
                if depth == ColorDepth::Mono {
                    out.push(c.glyph);
                    continue;
                }
                match (c.fg, c.bg) {
                    (None, _) => {
                        out.push_str("\x1b[0m");
                        out.push(c.glyph);
                    }
                    (Some(f), Some(b)) => {
                        sgr(&mut out, depth, f, false);
                        sgr(&mut out, depth, b, true);
                        out.push(c.glyph);
                    }
                    (Some(f), None) => {
                        out.push_str("\x1b[0m");
                        sgr(&mut out, depth, f, false);
                        out.push(c.glyph);
                    }
                }
            }
            if depth != ColorDepth::Mono {
                out.push_str("\x1b[0m");
            }
            out
        })
        .collect()
}

/// [`render`] written as terminal rows.
pub fn render_frame(mood: Mood, tick: u32, depth: impl Into<ColorDepth>, scale: Scale) -> Frame {
    render_frame_with(mood, tick, depth, scale, GlyphSet::Quadrants)
}

/// [`render_with`] written as terminal rows.
pub fn render_frame_with(
    mood: Mood,
    tick: u32,
    depth: impl Into<ColorDepth>,
    scale: Scale,
    glyphs: GlyphSet,
) -> Frame {
    let depth = depth.into();
    Frame {
        rows: cells_to_rows(&render_with(mood, tick, depth, scale, glyphs), depth),
    }
}

/// The 7x3 compact Guardian as terminal rows.
pub fn compact_frame(mood: Mood, tick: u32, depth: impl Into<ColorDepth>) -> Frame {
    render_frame(mood, tick, depth, Scale::Compact)
}

/// The plain ASCII rows: [`GlyphSet::Ascii`] without colour. What
/// `mini_frame` returns for [`ColorMode::None`].
pub(crate) fn ascii_rows(mood: Mood, tick: u32, scale: Scale) -> Vec<String> {
    render_with(mood, tick, ColorDepth::Mono, scale, GlyphSet::Ascii)
        .iter()
        .map(|row| row.iter().map(|c| c.glyph).collect())
        .collect()
}

/// The 256-colour accent for AMBER, exposed for tests.
#[cfg(test)]
pub(crate) fn accent_256_of_amber() -> Rgb {
    to_rgb(palette(ColorDepth::Ansi256, crate::AMBER).map_or(RIM, |p| p.accent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EYE_BRIGHT;
    /// Distinct truecolor cell colours of the Idle still frame at each
    /// scale (the snapshot in `the_large_frame_carries_more_detail_...`).
    const LARGE_DISTINCT: usize = 6;
    const WELCOME_DISTINCT: usize = 6;
    const MOODS: [Mood; 4] = [Mood::Idle, Mood::Working, Mood::Alert, Mood::Happy];

    const DEPTHS: [ColorDepth; 4] = [
        ColorDepth::TrueColor,
        ColorDepth::Ansi256,
        ColorDepth::Ansi16,
        ColorDepth::Mono,
    ];
    const SCALES: [Scale; 3] = [Scale::Welcome, Scale::Compact, Scale::Large];

    #[test]
    fn output_is_deterministic_and_sized() {
        for scale in SCALES {
            for depth in DEPTHS {
                for mood in MOODS {
                    for t in [0, 5, 23, 40] {
                        let a = render(mood, t, depth, scale);
                        assert_eq!(a, render(mood, t, depth, scale));
                        assert_eq!(a.len(), scale.rows());
                        assert!(a.iter().all(|r| r.len() == scale.cols()));
                    }
                }
            }
        }
    }

    #[test]
    fn only_quadrants_shades_full_block_and_space() {
        for scale in SCALES {
            for depth in DEPTHS {
                for mood in MOODS {
                    for t in 0..48 {
                        for c in render(mood, t, depth, scale).iter().flatten() {
                            assert!(GLYPHS.contains(&c.glyph), "{:?}", c.glyph);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn shades_only_appear_where_the_palette_is_small() {
        for depth in [ColorDepth::TrueColor, ColorDepth::Ansi256] {
            for mood in MOODS {
                for c in render(mood, 0, depth, Scale::Welcome).iter().flatten() {
                    assert!(!SHADES.iter().any(|(g, _)| *g == c.glyph));
                }
            }
        }
    }

    fn colours(cells: &[Vec<Cell>]) -> Vec<Rgb> {
        cells
            .iter()
            .flatten()
            .flat_map(|c| [c.fg, c.bg])
            .flatten()
            .collect()
    }

    #[test]
    fn colours_are_quantised_to_the_mode_palette() {
        for mood in MOODS {
            for t in 0..32 {
                let eye = pose(mood, t).eye_rgb;
                for depth in [ColorDepth::Ansi256, ColorDepth::Ansi16] {
                    let pal = palette(depth, eye).map(|p| p.colors).unwrap_or_default();
                    for scale in SCALES {
                        for c in colours(&render(mood, t, depth, scale)) {
                            assert!(pal.contains(&v3(c)), "{depth:?} {c:?}");
                        }
                    }
                }
            }
        }
        // 256: greys sit on the ramp (or black and white); the accent is a cube colour.
        for c in colours(&render(Mood::Idle, 0, ColorDepth::Ansi256, Scale::Welcome)) {
            let i = index_256(c);
            assert!(i >= 16, "{c:?} -> {i}");
            if c.0 == c.1 && c.1 == c.2 && c.0 != 0 && c.0 != 255 {
                assert!((232..=255).contains(&i));
            }
        }
        assert_eq!(accent_256_of_amber(), (255, 175, 0));
    }

    #[test]
    fn no_color_has_no_colour_and_no_escapes() {
        for scale in SCALES {
            for mood in MOODS {
                for t in 0..32 {
                    let cells = render(mood, t, ColorMode::None, scale);
                    assert!(colours(&cells).is_empty());
                    let rows = cells_to_rows(&cells, ColorDepth::Mono);
                    assert!(rows.iter().all(|r| !r.contains('\x1b')));
                    // Shade glyphs and blocks only: nothing from the ASCII fallback.
                    assert!(
                        rows.iter()
                            .flat_map(|r| r.chars())
                            .all(|g| GLYPHS.contains(&g))
                    );
                }
            }
        }
        let rows = render_frame(Mood::Idle, 0, ColorDepth::Mono, Scale::Welcome).rows;
        let all: String = rows.concat();
        assert!(
            all.contains('░') || all.contains('▒') || all.contains('▓'),
            "{rows:#?}"
        );
    }

    /// Near the eye colour and cool-tinted: the shell's flat light band and
    /// highlight are as bright but neutral.
    fn eye_like(c: Rgb, eye: Rgb) -> bool {
        crate::dist2(c, eye) < 60 * 60 && u16::from(c.2) > u16::from(c.0) + 15
    }

    #[test]
    fn compact_frame_has_visible_eyes_and_visor() {
        for depth in [ColorDepth::TrueColor, ColorDepth::Ansi256] {
            let cells = render(Mood::Idle, 0, depth, Scale::Compact);
            let pal_eye = palette(depth, EYE_BRIGHT).map_or(EYE_BRIGHT, |p| to_rgb(p.accent));
            let is_eye = |c: &Cell| {
                [c.fg, c.bg]
                    .into_iter()
                    .flatten()
                    .any(|x| eye_like(x, pal_eye))
            };
            // Two separate eye cells on one row, dark visor between them.
            let row = cells
                .iter()
                .find(|r| r.iter().filter(|c| is_eye(c)).count() >= 2)
                .expect("eye row");
            let eyes: Vec<usize> = (0..row.len()).filter(|&i| is_eye(&row[i])).collect();
            assert!(eyes.last().unwrap_or(&0) - eyes[0] >= 2, "{row:?}");
            let dark = |c: Rgb| luma(v3(c)) < 60.0;
            let visor_cells = row
                .iter()
                .filter(|c| [c.fg, c.bg].into_iter().flatten().any(dark))
                .count();
            assert!(visor_cells >= 3, "{row:?}");
        }
        // Without colour the eyes are still solid ink inside a lighter visor.
        let plain = ascii_rows(Mood::Idle, 0, Scale::Compact);
        assert!(
            plain.iter().any(|r| r.matches('O').count() >= 2),
            "{plain:#?}"
        );
    }

    #[test]
    fn round_body_edges_are_anti_aliased() {
        let cells = render(Mood::Idle, 0, ColorDepth::TrueColor, Scale::Welcome);
        // Edge cells: any cell touching the terminal background.
        let mut greys = std::collections::BTreeSet::new();
        for c in cells.iter().flatten() {
            if c.glyph != ' '
                && c.bg.is_none()
                && c.glyph != '█'
                && let Some(f) = c.fg
            {
                greys.insert(f);
            }
        }
        for (y, row) in cells.iter().enumerate() {
            for (x, c) in row.iter().enumerate() {
                let near_blank = [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)]
                    .iter()
                    .any(|(dx, dy)| {
                        let (xx, yy) = (x as i32 + dx, y as i32 + dy);
                        yy < 0
                            || xx < 0
                            || cells
                                .get(yy as usize)
                                .and_then(|r| r.get(xx as usize))
                                .is_none_or(|n| n.glyph == ' ')
                    });
                if near_blank && let Some(f) = c.fg {
                    greys.insert(f);
                }
            }
        }
        assert!(greys.len() >= 3, "{greys:?}");
    }

    #[test]
    fn blink_look_and_alert_still_survive_supersampling() {
        let differ = |a: u32, b: u32| {
            let (x, y) = (
                render(Mood::Idle, a, ColorDepth::TrueColor, Scale::Welcome),
                render(Mood::Idle, b, ColorDepth::TrueColor, Scale::Welcome),
            );
            x.iter()
                .flatten()
                .zip(y.iter().flatten())
                .filter(|(p, q)| p != q)
                .count()
        };
        assert!(differ(22, 23) >= 2);
        // Centre hold, the eased move into the left look, the right hold.
        let (centre, moving, right) = (4, crate::LOOK_HOLD + 4, 3 * crate::LOOK_SEGMENT + 4);
        assert!(
            differ(centre, moving) > 0 && differ(centre, right) > 0 && differ(moving, right) > 0
        );
        let still = render(Mood::Alert, 0, ColorDepth::Ansi16, Scale::Compact);
        for t in 1..64 {
            assert_eq!(
                render(Mood::Alert, t, ColorDepth::Ansi16, Scale::Compact),
                still
            );
        }
        assert_ne!(
            ascii_rows(Mood::Idle, 22, Scale::Welcome),
            ascii_rows(Mood::Idle, 23, Scale::Welcome)
        );
    }

    #[test]
    fn sixteen_colour_eyes_use_the_accent_and_emit_system_codes() {
        let cells = render(Mood::Alert, 0, ColorDepth::Ansi16, Scale::Welcome);
        assert!(
            colours(&cells).contains(&(205, 205, 0)),
            "amber eyes are yellow"
        );
        let rows = cells_to_rows(&cells, ColorDepth::Ansi16);
        for part in rows.concat().split("\x1b[").skip(1) {
            let code: u8 = part
                .split('m')
                .next()
                .unwrap_or_default()
                .parse()
                .unwrap_or(255);
            assert!(
                code == 0
                    || (30..=37).contains(&code)
                    || (40..=47).contains(&code)
                    || (90..=97).contains(&code)
                    || (100..=107).contains(&code),
                "code {code}"
            );
        }
    }

    #[test]
    fn frame_zero_invariants() {
        let cells = render(Mood::Idle, 0, ColorDepth::TrueColor, Scale::Welcome);
        // The covered quadrants mirror left to right (centred pose).
        let q = quads(&pose(Mood::Idle, 0), Scale::Welcome);
        let cols = Scale::Welcome.cols();
        for row in &q {
            for x in 0..cols {
                let (a, b) = (row[x], row[cols - 1 - x]);
                assert_eq!(a[0].rgb.is_some(), b[1].rgb.is_some());
                assert_eq!(a[2].rgb.is_some(), b[3].rgb.is_some());
            }
        }
        // Blank corners.
        let last = cells.len() - 1;
        for (y, x) in [(0, 0), (0, cols - 1), (last, 0), (last, cols - 1)] {
            assert_eq!(cells[y][x], Cell::BLANK);
        }
        // Eye cells are brighter than any shell colour.
        let eye = |c: &Cell| c.fg.is_some_and(|f| eye_like(f, EYE_BRIGHT));
        let brightest_eye = cells
            .iter()
            .flatten()
            .filter(|c| eye(c))
            .filter_map(|c| c.fg)
            .map(|f| v3(f)[2])
            .fold(0.0, f32::max);
        assert!(brightest_eye >= 240.0, "{brightest_eye}");
        // No colour escapes without colour.
        let plain = render_frame(Mood::Idle, 0, ColorDepth::Mono, Scale::Welcome).rows;
        assert!(plain.iter().all(|r| !r.contains('\x1b')));
    }

    #[test]
    fn every_glyph_set_fills_the_same_grid() {
        for scale in SCALES {
            for depth in DEPTHS {
                for glyphs in [GlyphSet::Quadrants, GlyphSet::HalfBlocks, GlyphSet::Ascii] {
                    let cells = render_with(Mood::Idle, 0, depth, scale, glyphs);
                    assert_eq!(cells.len(), scale.rows());
                    assert!(cells.iter().all(|r| r.len() == scale.cols()));
                    for c in cells.iter().flatten() {
                        let ok = match glyphs {
                            GlyphSet::Quadrants => GLYPHS.contains(&c.glyph),
                            GlyphSet::HalfBlocks => " ▀▄█░▒▓".contains(c.glyph),
                            GlyphSet::Ascii => c.glyph.is_ascii(),
                        };
                        assert!(ok, "{glyphs:?} {:?}", c.glyph);
                    }
                }
            }
        }
        let rows = ascii_rows(Mood::Idle, 0, Scale::Welcome);
        assert!(
            rows.iter()
                .any(|r| r.contains("OO") && r.matches('O').count() == 4),
            "{rows:#?}"
        );
    }

    #[test]
    fn glyph_set_detection() {
        let env = |term: &'static str| move |k: &str| (k == "TERM").then(|| term.to_string());
        assert_eq!(
            GlyphSet::detect_from(&env("linux"), true),
            GlyphSet::HalfBlocks
        );
        assert_eq!(GlyphSet::detect_from(&env("dumb"), true), GlyphSet::Ascii);
        // A plain xterm takes block glyphs from its font: half blocks tile.
        assert_eq!(
            GlyphSet::detect_from(&env("xterm-256color"), true),
            GlyphSet::HalfBlocks
        );
        assert_eq!(
            GlyphSet::detect_from(&env("xterm-256color"), false),
            GlyphSet::Ascii
        );
        assert_eq!(GlyphSet::detect_from(&|_| None, true), GlyphSet::HalfBlocks);
        // An explicit `GOVRUN_GLYPHS=ascii` wins whatever the terminal is.
        for (term, vt) in [
            ("xterm-kitty", true),
            ("dumb", true),
            ("xterm-256color", false),
        ] {
            let e = move |k: &str| match k {
                "TERM" => Some(term.to_string()),
                "GOVRUN_GLYPHS" => Some(" ASCII ".to_string()),
                "KITTY_WINDOW_ID" => Some("1".to_string()),
                _ => None,
            };
            assert_eq!(
                GlyphSet::detect_from(&e, vt),
                GlyphSet::Ascii,
                "{term} {vt}"
            );
        }
        // Terminals that draw block elements themselves get quadrants.
        let pair = |a: (&'static str, &'static str), b: (&'static str, &'static str)| {
            move |k: &str| {
                [a, b]
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            GlyphSet::detect_from(&env("xterm-kitty"), true),
            GlyphSet::Quadrants
        );
        assert_eq!(
            GlyphSet::detect_from(
                &pair(("TERM", "xterm-256color"), ("TERM_PROGRAM", "WezTerm")),
                true
            ),
            GlyphSet::Quadrants
        );
        assert_eq!(
            GlyphSet::detect_from(&pair(("TERM", "xterm-256color"), ("WT_SESSION", "1")), true),
            GlyphSet::Quadrants
        );
        // macOS Terminal and iTerm2 leave seams between quadrant cells.
        assert_eq!(
            GlyphSet::detect_from(
                &pair(
                    ("TERM", "xterm-256color"),
                    ("TERM_PROGRAM", "Apple_Terminal")
                ),
                true
            ),
            GlyphSet::HalfBlocks
        );
        assert_eq!(
            GlyphSet::detect_from(
                &pair(("TERM", "xterm-256color"), ("TERM_PROGRAM", "iTerm.app")),
                true
            ),
            GlyphSet::HalfBlocks
        );
        // The override wins, in either direction, but never over `dumb`.
        assert_eq!(
            GlyphSet::detect_from(
                &pair(("TERM", "xterm-256color"), ("GOVRUN_GLYPHS", "quadrants")),
                true
            ),
            GlyphSet::Quadrants
        );
        assert_eq!(
            GlyphSet::detect_from(
                &pair(("TERM", "xterm-kitty"), ("GOVRUN_GLYPHS", "half")),
                true
            ),
            GlyphSet::HalfBlocks
        );
        assert_eq!(
            GlyphSet::detect_from(
                &pair(("TERM", "xterm-kitty"), ("GOVRUN_GLYPHS", "ascii")),
                true
            ),
            GlyphSet::Ascii
        );
        assert_eq!(
            GlyphSet::detect_from(
                &pair(("TERM", "dumb"), ("GOVRUN_GLYPHS", "quadrants")),
                true
            ),
            GlyphSet::Ascii
        );
    }

    #[test]
    fn large_scale_is_28_by_10_in_the_allowed_glyphs() {
        assert_eq!((Scale::Large.cols(), Scale::Large.rows()), (28, 10));
        for depth in DEPTHS {
            for mood in MOODS {
                for t in [0, 5, 22, 23, 40] {
                    let cells = render(mood, t, depth, Scale::Large);
                    assert_eq!(cells.len(), 10);
                    assert!(cells.iter().all(|r| r.len() == 28));
                    for c in cells.iter().flatten() {
                        assert!(GLYPHS.contains(&c.glyph), "{:?}", c.glyph);
                    }
                }
            }
        }
        // Blank corners and a covered middle: the bot fills the frame.
        let cells = render(Mood::Idle, 0, ColorDepth::TrueColor, Scale::Large);
        for (y, x) in [(0, 0), (0, 23), (9, 0), (9, 23)] {
            assert_eq!(cells[y][x], Cell::BLANK);
        }
        assert!(cells[5][12].fg.is_some());
        // The ASCII fallback keeps two `O` eyes apart.
        let rows = ascii_rows(Mood::Idle, 0, Scale::Large);
        assert!(
            rows.iter()
                .any(|r| r.matches('O').count() == 8 && r.contains("OOOO")),
            "{rows:#?}"
        );
    }

    /// Distinct colours in a frame's cells, foreground and background.
    fn distinct(cells: &[Vec<Cell>]) -> usize {
        colours(cells)
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    #[test]
    fn the_large_frame_carries_more_detail_than_the_welcome_frame() {
        for mood in MOODS {
            let large = distinct(&render(mood, 0, ColorDepth::TrueColor, Scale::Large));
            let welcome = distinct(&render(mood, 0, ColorDepth::TrueColor, Scale::Welcome));
            // The large icon is the welcome icon doubled: the same tones
            // over four times the cells.
            assert!(
                large >= welcome,
                "{mood:?}: large {large}, welcome {welcome}"
            );
        }
        // Snapshot of the Idle still frame's counts, so a change to the
        // sampler that loses detail shows up here.
        let large = distinct(&render(Mood::Idle, 0, ColorDepth::TrueColor, Scale::Large));
        let welcome = distinct(&render(
            Mood::Idle,
            0,
            ColorDepth::TrueColor,
            Scale::Welcome,
        ));
        assert_eq!((large, welcome), (LARGE_DISTINCT, WELCOME_DISTINCT));
    }

    #[test]
    fn each_quadrant_is_the_box_mean_of_its_samples() {
        // A quadrant straddling the helmet's lit edge averages bright and
        // rim samples into a tone between them: never nearest-neighbour.
        let q = quads(&pose(Mood::Idle, 0), Scale::Large);
        let lit = v3(LIGHT_RGB);
        let between = q.iter().flatten().flatten().filter_map(|x| x.rgb).any(|c| {
            let l = luma(c);
            l > luma(RIM) + 20.0 && l < luma(lit) - 20.0 && !(0..3).all(|i| c[i] == c[0])
        });
        assert!(between);
        const { assert!(SUB * SUB >= 16, "at least 16 samples per quadrant") };
    }

    #[test]
    fn silver_and_visor_keep_several_shades_in_256() {
        for scale in [Scale::Welcome, Scale::Large] {
            let cells = render(Mood::Idle, 0, ColorDepth::Ansi256, scale);
            let idx: std::collections::BTreeSet<u8> =
                colours(&cells).into_iter().map(index_256).collect();
            // Silver: light greys on the ramp.
            let silver = idx.iter().filter(|&&i| (244..=255).contains(&i)).count();
            // Visor: the darkest greys (black or the ramp's bottom).
            let dark = idx
                .iter()
                .filter(|&&i| i == 16 || (232..=238).contains(&i))
                .count();
            assert!(silver >= 3, "{scale:?} silver {idx:?}");
            assert!(dark >= 2, "{scale:?} visor {idx:?}");
            if scale == Scale::Large {
                assert!(silver >= 3, "large silver {idx:?}");
            }
        }
    }

    #[test]
    fn repeated_frames_come_from_the_cache() {
        let a = render(Mood::Working, 3, ColorDepth::Ansi256, Scale::Compact);
        // The same tick renders the same frame from one cache entry.
        assert_eq!(
            a,
            render(Mood::Working, 3, ColorDepth::Ansi256, Scale::Compact)
        );
        let p = pose(Mood::Working, 3);
        let key = (
            Scale::Compact,
            ColorDepth::Ansi256,
            GlyphSet::Quadrants,
            pose_key(&p),
        );
        let hit = CACHE
            .lock()
            .map(|c| c.cells.iter().any(|(k, v)| *k == key && *v == a))
            .unwrap_or(false);
        assert!(hit);
    }
}
