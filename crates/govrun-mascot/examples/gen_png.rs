//! Draws the embedded Guardian PNGs from the head the terminal shows: two
//! antennae, a grey shell, the visor (the one coloured surface) and the
//! Warden's face on it. Run from the workspace root:
//! `cargo run -p govrun-mascot --example gen_png [OUT_DIR]`
//! The PNGs go to a temp folder (`govrun-mascot-png`) unless `OUT_DIR` is
//! given, so a run never touches `assets/`. Copy a result over `assets/` by
//! hand when it looks right.
//!
//! Writes, each on a transparent canvas:
//! - `guardian.png` (196x168, the 14x6 cell box at a 1:2 cell aspect): a
//!   teal visor and the done smile, the turn-ended notice and the image
//!   renderers' Guardian;
//! - `guardian-ask.png` (196x168): an amber visor and `?`, the approval
//!   notice;
//! - `guardian-512.png` (512x512): the teal head square, the source of
//!   `guardian.icns` (`sips` to each size, then `iconutil -c icns`).
//!
//! The colours are the theme roles' dark values (govrun-tui theme.rs):
//! the shell in the secondary grey, the visor in teal or the ask amber,
//! the face in the dark text-on-state tone.

use std::path::Path;

use image::imageops::{self, FilterType};
use image::{Rgba, RgbaImage};

/// The image renderers' canvas: 14 columns by 6 rows of 1:2 cells.
const OUT_W: u32 = 196;
const OUT_H: u32 = 168;
/// Supersampling factor: shapes are drawn this much larger, then reduced.
const SS: f32 = 4.0;

const SHELL: [u8; 3] = [0xb4, 0xc0, 0xcc];
const SHELL_EDGE: [u8; 3] = [0x7a, 0x87, 0x97];
const TEAL: [u8; 3] = [0x2d, 0xd4, 0xbf];
const AMBER: [u8; 3] = [0xf5, 0x9e, 0x0b];
const FACE: [u8; 3] = [0x0d, 0x11, 0x17];

/// What the face on the visor says.
#[derive(Clone, Copy, PartialEq)]
enum Mouth {
    /// `◉◡◉`: the turn ended.
    Smile,
    /// `◉?◉`: an approval waits.
    Ask,
}

/// Paints `c` where `inside(x, y)` holds (x, y in head units, 0..196 by
/// 0..168, scaled by `k` and offset by `off`), on an image `ss` times the
/// final size.
fn paint(
    img: &mut RgbaImage,
    k: f32,
    off: (f32, f32),
    c: [u8; 3],
    inside: impl Fn(f32, f32) -> bool,
) {
    let (w, h) = img.dimensions();
    for py in 0..h {
        for px in 0..w {
            let x = (px as f32 + 0.5) / (SS * k) - off.0;
            let y = (py as f32 + 0.5) / (SS * k) - off.1;
            if inside(x, y) {
                img.put_pixel(px, py, Rgba([c[0], c[1], c[2], 255]));
            }
        }
    }
}

fn round_rect(x: f32, y: f32, r: (f32, f32, f32, f32), radius: f32) -> bool {
    let (x0, y0, x1, y1) = r;
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + radius, x1 - radius);
    let cy = y.clamp(y0 + radius, y1 - radius);
    (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

fn segment(x: f32, y: f32, a: (f32, f32), b: (f32, f32), width: f32) -> bool {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    let (qx, qy) = (a.0 + t * dx, a.1 + t * dy);
    (x - qx).powi(2) + (y - qy).powi(2) <= (width / 2.0).powi(2)
}

fn disc(x: f32, y: f32, c: (f32, f32), r: f32) -> bool {
    (x - c.0).powi(2) + (y - c.1).powi(2) <= r * r
}

/// A ring arc around `c`, radius `r`, stroke `width`, between `from` and
/// `to` radians (y down).
fn arc(x: f32, y: f32, c: (f32, f32), r: f32, width: f32, from: f32, to: f32) -> bool {
    let d = ((x - c.0).powi(2) + (y - c.1).powi(2)).sqrt();
    let a = (y - c.1).atan2(x - c.0);
    (d - r).abs() <= width / 2.0 && a >= from && a <= to
}

/// The head in head units (196x168), drawn at scale `k` with offset `off`.
fn head(img: &mut RgbaImage, k: f32, off: (f32, f32), visor: [u8; 3], mouth: Mouth) {
    // Antennae: a stroke and a dot each side.
    for (base, tip) in [((74.0, 46.0), (54.0, 18.0)), ((122.0, 46.0), (142.0, 18.0))] {
        paint(img, k, off, SHELL, |x, y| segment(x, y, base, tip, 7.0));
        paint(img, k, off, SHELL, |x, y| disc(x, y, tip, 9.0));
    }
    // The shell: an edge, then the face of it.
    paint(img, k, off, SHELL_EDGE, |x, y| {
        round_rect(x, y, (30.0, 42.0, 166.0, 156.0), 34.0)
    });
    paint(img, k, off, SHELL, |x, y| {
        round_rect(x, y, (35.0, 47.0, 161.0, 151.0), 29.0)
    });
    // The visor.
    paint(img, k, off, visor, |x, y| {
        round_rect(x, y, (48.0, 72.0, 148.0, 126.0), 20.0)
    });
    // The eyes: a ring with a pupil, `◉`.
    for c in [(74.0, 99.0), (122.0, 99.0)] {
        paint(img, k, off, FACE, |x, y| arc(x, y, c, 11.0, 4.0, -4.0, 4.0));
        paint(img, k, off, FACE, |x, y| disc(x, y, c, 5.5));
    }
    match mouth {
        // `◡` between the eyes, low.
        Mouth::Smile => paint(img, k, off, FACE, |x, y| {
            arc(
                x,
                y,
                (98.0, 104.0),
                8.0,
                4.0,
                0.35,
                std::f32::consts::PI - 0.35,
            )
        }),
        // `?` between the eyes.
        Mouth::Ask => {
            paint(img, k, off, FACE, |x, y| {
                arc(x, y, (98.0, 92.0), 6.5, 4.0, -std::f32::consts::PI, 1.2)
            });
            paint(img, k, off, FACE, |x, y| {
                segment(x, y, (100.5, 98.0), (98.0, 103.0), 4.0)
            });
            paint(img, k, off, FACE, |x, y| disc(x, y, (98.0, 111.0), 2.6));
        }
    }
}

fn render(w: u32, h: u32, k: f32, off: (f32, f32), visor: [u8; 3], mouth: Mouth) -> RgbaImage {
    let mut big = RgbaImage::from_pixel(
        (w as f32 * SS) as u32,
        (h as f32 * SS) as u32,
        Rgba([0, 0, 0, 0]),
    );
    head(&mut big, k, off, visor, mouth);
    imageops::resize(&big, w, h, FilterType::Triangle)
}

fn save(img: &RgbaImage, path: &Path) {
    img.save(path).expect("write png");
    println!("wrote {}", path.display());
}

fn main() {
    let out = std::env::args()
        .nth(1)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("govrun-mascot-png"));
    std::fs::create_dir_all(&out).expect("create output dir");
    save(
        &render(OUT_W, OUT_H, 1.0, (0.0, 0.0), TEAL, Mouth::Smile),
        &out.join("guardian.png"),
    );
    save(
        &render(OUT_W, OUT_H, 1.0, (0.0, 0.0), AMBER, Mouth::Ask),
        &out.join("guardian-ask.png"),
    );
    // Square: the head scaled to 512 wide with room, centred.
    let k = 480.0 / OUT_W as f32;
    let off = (
        (512.0 / k - OUT_W as f32) / 2.0,
        (512.0 / k - OUT_H as f32) / 2.0,
    );
    save(
        &render(512, 512, k, off, TEAL, Mouth::Smile),
        &out.join("guardian-512.png"),
    );
}
