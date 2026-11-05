//! The Guardian as a flat icon: hand-drawn pixel art, 14 pixels wide and
//! 10 tall, drawn with half blocks so it is five terminal rows, or doubled
//! to 28 by 20 pixels (ten rows) on a roomy terminal.
//!
//! This is the bot the harness shows. The neat terminal mascots (a few rows
//! of block glyphs in a handful of flat colours) read well in every font
//! and terminal; a shaded sprite squeezed into cells does not. Half blocks
//! (`▀ ▄ █`) are in every monospace font, and a cell's background carries
//! its lower pixel so a terminal that leaves a gap under the glyph shows
//! the lower colour, never a hole.
//!
//! Tones: silver body, a light highlight, the dark visor, the eyes, grey
//! ear pods and a dark rim. The eyes blink, glance and change colour with
//! the mood exactly as the sprite's do (see [`crate::pose`]).

use crate::smooth::{Cell, ColorDepth, GLYPHS, GlyphSet, best_one, palette, to_rgb, v3};
use crate::{Eyes, Pose, Rgb};

/// Icon width in pixels and in terminal columns at scale 1.
pub const ICON_COLS: usize = 14;
/// Icon height in pixels at scale 1.
pub const ICON_PX_ROWS: usize = 10;
/// Icon height in terminal rows at scale 1 (two pixels per row).
pub const ICON_ROWS: usize = ICON_PX_ROWS / 2;

/// The art. `.` is empty, `S` silver, `L` the highlight, `V` the visor,
/// `E` an eye, `P` an ear pod, `D` the dark rim.
const ART: [&str; ICON_PX_ROWS] = [
    "....SSSSSS....",
    "..SSLLSSSSSS..",
    ".SSLSSSSSSSSS.",
    "PSSVVVVVVVVSSP",
    "PSSVEEVVEEVSSP",
    "PSSVVVVVVVVSSP",
    ".SSSSSSSSSSSS.",
    ".DSSSSSSSSSSD.",
    "..DDSSSSSSDD..",
    "....DDDDDD....",
];

// The app icon's own colours: the mascot's palette (see `lib.rs`),
// allow-listed in `govrun-tui/tests/colour_literals.rs`.
const SILVER: Rgb = (208, 212, 220);
const LIGHT: Rgb = (238, 240, 244);
const VISOR: Rgb = (14, 16, 24);
const POD: Rgb = (150, 157, 170);
const RIM: Rgb = (62, 66, 76);

/// The pixel rows for a pose: the art with the eyes moved, shut, widened
/// or smiling, at `factor` (1 or 2) pixels per art pixel.
fn pixels(p: &Pose, factor: usize) -> Vec<Vec<u8>> {
    let mut art: Vec<Vec<u8>> = ART.iter().map(|r| r.bytes().collect()).collect();
    // Eyes start as visor; the pose draws them.
    for row in art.iter_mut() {
        for b in row.iter_mut() {
            if *b == b'E' {
                *b = b'V';
            }
        }
    }
    let dx = p.glance_px().0;
    let eye_cols: [usize; 4] = [4, 5, 8, 9];
    let shifted = |c: usize| -> Option<usize> {
        let x = c as i32 + dx;
        // The eyes stay inside the visor (columns 3..=10).
        (3..=10).contains(&x).then_some(x as usize)
    };
    match p.eyes {
        Eyes::Closed => {}
        Eyes::Open => {
            for c in eye_cols {
                if let Some(x) = shifted(c) {
                    art[4][x] = b'E';
                }
            }
        }
        Eyes::Wide => {
            for c in eye_cols {
                if let Some(x) = shifted(c) {
                    art[3][x] = b'E';
                    art[4][x] = b'E';
                }
            }
        }
        Eyes::Smile => {
            // Raised eyes: the upper visor row, the outer pixel of each.
            for c in [4usize, 9] {
                if let Some(x) = shifted(c) {
                    art[3][x] = b'E';
                }
            }
            for c in [5usize, 8] {
                if let Some(x) = shifted(c) {
                    art[4][x] = b'E';
                }
            }
        }
    }
    if factor == 1 {
        return art;
    }
    let mut out = Vec::with_capacity(ICON_PX_ROWS * factor);
    for row in art {
        let wide: Vec<u8> = row
            .iter()
            .flat_map(|&b| std::iter::repeat_n(b, factor))
            .collect();
        for _ in 0..factor {
            out.push(wide.clone());
        }
    }
    out
}

fn tone(b: u8, p: &Pose) -> Option<Rgb> {
    match b {
        b'S' => Some(SILVER),
        b'L' => Some(LIGHT),
        b'V' => Some(VISOR),
        b'E' => Some(p.eye_rgb),
        b'P' => Some(POD),
        b'D' => Some(RIM),
        _ => None,
    }
}

fn ascii(b: u8) -> char {
    match b {
        b'E' => 'O',
        b'V' => ':',
        b'P' => '=',
        b'.' => ' ',
        _ => '#',
    }
}

/// The tone of a pixel snapped to the depth's palette: eyes take the
/// palette's accent, everything else its nearest colour.
fn snapped(b: u8, p: &Pose, depth: ColorDepth) -> Option<Rgb> {
    let rgb = tone(b, p)?;
    let pal = palette(depth, p.eye_rgb);
    Some(match (pal.as_ref(), b) {
        (Some(pal), b'E') => to_rgb(pal.accent),
        (Some(pal), _) => to_rgb(best_one(Some(pal), &[v3(rgb)])),
        (None, _) => rgb,
    })
}

/// Ink for a pixel without colour: the body and eyes are solid, the pods
/// and rim are shaded, the visor is a hole.
fn ink(b: u8) -> Option<char> {
    match b {
        b'S' | b'L' | b'E' => Some('█'),
        b'P' => Some('▒'),
        b'D' => Some('░'),
        _ => None,
    }
}

/// The icon's cells for a pose at `factor` pixels per art pixel: half
/// blocks with the upper pixel in the foreground and the lower in the
/// background; without colour the same blocks and shades in the terminal's
/// foreground; with the ASCII glyph set, one character per cell.
pub(crate) fn icon_cells(
    p: &Pose,
    depth: ColorDepth,
    glyphs: GlyphSet,
    factor: usize,
) -> Vec<Vec<Cell>> {
    let px = pixels(p, factor.clamp(1, 2));
    let blank = Cell {
        glyph: ' ',
        fg: None,
        bg: None,
    };
    px.chunks(2)
        .map(|pair| {
            let (top, bottom) = (&pair[0], &pair[1]);
            (0..top.len())
                .map(|x| {
                    let (t, b) = (top[x], bottom[x]);
                    if glyphs == GlyphSet::Ascii {
                        // One character per cell: an eye wins, then the upper pixel.
                        let pick = if b == b'E' || t == b'.' { b } else { t };
                        let glyph = ascii(pick);
                        let fg = if depth == ColorDepth::Mono {
                            None
                        } else {
                            snapped(pick, p, depth)
                        };
                        return Cell {
                            glyph,
                            fg,
                            bg: None,
                        };
                    }
                    if depth == ColorDepth::Mono {
                        let cell = match (ink(t), ink(b)) {
                            (None, None) => blank,
                            (Some(g), Some(h)) if g == h => Cell {
                                glyph: g,
                                fg: None,
                                bg: None,
                            },
                            (Some(_), Some(_)) | (Some(_), None) => Cell {
                                glyph: if ink(b).is_some() { '█' } else { '▀' },
                                fg: None,
                                bg: None,
                            },
                            (None, Some(_)) => Cell {
                                glyph: '▄',
                                fg: None,
                                bg: None,
                            },
                        };
                        debug_assert!(GLYPHS.contains(&cell.glyph));
                        return cell;
                    }
                    match (snapped(t, p, depth), snapped(b, p, depth)) {
                        (None, None) => blank,
                        (Some(f), None) => Cell {
                            glyph: '▀',
                            fg: Some(f),
                            bg: None,
                        },
                        (None, Some(f)) => Cell {
                            glyph: '▄',
                            fg: Some(f),
                            bg: None,
                        },
                        (Some(f), Some(g)) if f == g => Cell {
                            glyph: '█',
                            fg: Some(f),
                            bg: None,
                        },
                        (Some(f), Some(g)) => Cell {
                            glyph: '▀',
                            fg: Some(f),
                            bg: Some(g),
                        },
                    }
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Mood, pose};

    #[test]
    fn the_icon_is_fourteen_by_five_and_doubles_cleanly() {
        let p = pose(Mood::Idle, 0);
        let one = icon_cells(&p, ColorDepth::TrueColor, GlyphSet::HalfBlocks, 1);
        assert_eq!(one.len(), ICON_ROWS);
        assert!(one.iter().all(|r| r.len() == ICON_COLS));
        let two = icon_cells(&p, ColorDepth::TrueColor, GlyphSet::HalfBlocks, 2);
        assert_eq!(two.len(), ICON_ROWS * 2);
        assert!(two.iter().all(|r| r.len() == ICON_COLS * 2));
        // Doubling repeats each cell's upper pixel across two columns.
        assert_eq!(two[4][8].fg, one[2][4].fg);
    }

    #[test]
    fn eyes_show_open_hide_closed_and_glance() {
        let open = icon_cells(
            &pose(Mood::Idle, 0),
            ColorDepth::TrueColor,
            GlyphSet::HalfBlocks,
            1,
        );
        let eye = crate::EYE_BRIGHT;
        let eye_cells = |cells: &Vec<Vec<Cell>>| {
            cells[2]
                .iter()
                .enumerate()
                .filter(|(_, c)| c.fg == Some(eye) || c.bg == Some(eye))
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        assert_eq!(eye_cells(&open), vec![4, 5, 8, 9]);
        let shut = Pose {
            eyes: Eyes::Closed,
            ..pose(Mood::Idle, 0)
        };
        assert!(
            eye_cells(&icon_cells(
                &shut,
                ColorDepth::TrueColor,
                GlyphSet::HalfBlocks,
                1
            ))
            .is_empty()
        );
        let left = Pose {
            glance: (-1.0, 0.0),
            ..pose(Mood::Idle, 0)
        };
        assert_eq!(
            eye_cells(&icon_cells(
                &left,
                ColorDepth::TrueColor,
                GlyphSet::HalfBlocks,
                1
            )),
            vec![3, 4, 7, 8]
        );
    }

    #[test]
    fn only_half_blocks_and_spaces_with_colour_and_ascii_without() {
        let p = pose(Mood::Idle, 0);
        let cells = icon_cells(&p, ColorDepth::TrueColor, GlyphSet::HalfBlocks, 1);
        assert!(
            cells
                .iter()
                .flatten()
                .all(|c| matches!(c.glyph, ' ' | '▀' | '▄' | '█'))
        );
        // A lower pixel under an upper one rides in the background, so a gap
        // below the glyph shows the lower colour.
        assert!(
            cells
                .iter()
                .flatten()
                .any(|c| c.glyph == '▀' && c.bg.is_some())
        );
        let mono = icon_cells(&p, ColorDepth::Mono, GlyphSet::HalfBlocks, 1);
        assert!(
            mono.iter()
                .flatten()
                .all(|c| c.fg.is_none() && c.bg.is_none())
        );
        assert!(mono.iter().flatten().all(|c| GLYPHS.contains(&c.glyph)));
        // The visor is a hole, so the eye row mixes blocks and spaces.
        assert!(mono[2].iter().any(|c| c.glyph == ' ') && mono[2].iter().any(|c| c.glyph == '█'));
        let ascii = icon_cells(&p, ColorDepth::TrueColor, GlyphSet::Ascii, 1);
        assert!(ascii.iter().flatten().all(|c| c.glyph.is_ascii()));
    }
}
