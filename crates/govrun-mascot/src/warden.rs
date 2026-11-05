//! The Warden: the Guardian's face, one grammar at every size.
//!
//! Original glyph art: two eyes and a mouth between them. The same six
//! faces draw the 5-column strip, the 9x3 [`visor`], the eye row of the
//! 4-row head, each child agent on the agents strip and the notice icon:
//!
//! | state | face | colour | motion |
//! |---|---|---|---|
//! | idle | `◉_◉` | grey | one blink `-_-` every 72 ticks (6 s) |
//! | thinking | `◌_◌` | grey | pulses between two greys at 1 Hz |
//! | working | `_◉◉` `◉_◉` `◉◉_` | teal | eyes scan, a frame per 6 ticks |
//! | ask | `◉?◉` | amber | still, held until answered |
//! | blocked | `✕_✕` | red | still, held until the next key |
//! | done | `◉◡◉` | green | [`DONE_TICKS`], then idle |
//!
//! ASCII twins: `o_o` `-_-` `._.` `_oo`/`o_o`/`oo_` `o?o` `x_x` `^_^`;
//! without colour the glyphs alone tell the states apart (a still
//! working face is `_◉◉`, never the idle `◉_◉`). A flag that did not stop
//! the call is `◉!◉` in amber; a sensor running is working.
//!
//! Rules for using the face:
//! 1. One face per surface: the strip at the head of the harness's status
//!    row, the head in the mascot block, one face per child on the agents
//!    strip.
//! 2. Motion only when it means something: idle blinks, thinking pulses,
//!    working scans, done smiles; ask, block and flag hold still. Reduced
//!    motion: the caller passes tick 0, every face still.
//! 3. Colour is state only: grey, the one teal, amber, red, green. Every
//!    tint is a theme role's dark value.
//! 4. Reserved cells: width is 5 and 9 in every mode and frame.
//! 5. Truth: state comes from recorded events only; it never talks.

use super::{
    ALLOW_RGB, ColorMode, DANGER_RGB, Frame, MUTED_RGB, RESET, Rgb, SECONDARY_RGB, TEAL_RGB,
    WARNING_RGB, fg,
};

/// Every glyph the Warden draws, frames and corners: each is East Asian
/// Neutral and in both JetBrains Mono and Menlo, except the done mouth `◡`,
/// which JetBrains Mono lacks (a terminal draws it from a fallback font in
/// the same single cell). A glyph outside this set fails the tests.
pub const GLYPHS: &str = "◉◌✕◡▗▖▝▘_-?!";

/// Ticks each frame is held where a state does not say otherwise: 250 ms
/// at 12 ticks per second.
pub const TICKS_PER_FRAME: u32 = 3;
/// Idle shows the blink frame when `tick % BLINK_EVERY == BLINK_EVERY - 1`
/// (72 ticks, 6 s at 12 Hz).
pub const BLINK_EVERY: u32 = 72;
/// How long the done face shows before idle: 24 ticks, 2 s.
pub const DONE_TICKS: u32 = 24;

/// What the small face is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WardenState {
    Idle,
    /// Thinking: waiting on the model.
    Waiting,
    /// Working: a tool runs.
    Tool,
    /// A sensor runs: drawn as working.
    Sensor,
    Ask,
    Blocked,
    Flagged,
    Relaxed,
    /// The turn ended and nothing waits.
    Done,
}

/// True when `GOVRUN_REDUCED_MOTION=1` is set. This is the only env read in the
/// module: callers cache it once and, when true, pass `tick = 0` to [`strip`]
/// and [`visor`], which always show the state's first (never a blink) frame.
pub fn reduced_motion() -> bool {
    reduced_motion_from(|k| std::env::var(k).ok())
}

/// [`reduced_motion`] against an explicit environment lookup.
pub fn reduced_motion_from(env: impl Fn(&str) -> Option<String>) -> bool {
    env("GOVRUN_REDUCED_MOTION").is_some_and(|v| v.trim() == "1")
}

/// One face: left eye, mouth, right eye.
type Face = [&'static str; 3];

/// Frame table for one state: glyph faces, plain faces, the optional blink
/// (fancy, plain), the ticks each frame holds and the tints it steps
/// through on the same clock (one tint: no pulse).
struct Def {
    fancy: &'static [Face],
    plain: &'static [Face],
    blink: Option<(Face, Face)>,
    every: u32,
    tints: &'static [Rgb],
}

// Every glyph below is East Asian Neutral or Narrow (or ASCII), so `width`
// and `width_cjk` agree and the face is stable on wide-ambiguous terminals,
// and every one is in both JetBrains Mono and Menlo ([`GLYPHS`]).
fn def(state: WardenState) -> Def {
    use WardenState::*;
    match state {
        // Relaxed is an alias of Idle.
        Idle | Relaxed => Def {
            fancy: &[["◉", "_", "◉"]],
            plain: &[["o", "_", "o"]],
            blink: Some((["-", "_", "-"], ["-", "_", "-"])),
            every: TICKS_PER_FRAME,
            tints: &[SECONDARY_RGB],
        },
        Waiting => Def {
            fancy: &[["◌", "_", "◌"]],
            plain: &[[".", "_", "."]],
            blink: None,
            every: 6,
            tints: &[SECONDARY_RGB, MUTED_RGB],
        },
        // A sensor folds into working. The scan goes right, centre, left,
        // centre; the still frame (tick 0) is never the idle face.
        Tool | Sensor => Def {
            fancy: &[
                ["_", "◉", "◉"],
                ["◉", "_", "◉"],
                ["◉", "◉", "_"],
                ["◉", "_", "◉"],
            ],
            plain: &[
                ["_", "o", "o"],
                ["o", "_", "o"],
                ["o", "o", "_"],
                ["o", "_", "o"],
            ],
            blink: None,
            every: 6,
            tints: &[TEAL_RGB],
        },
        Ask => Def {
            fancy: &[["◉", "?", "◉"]],
            plain: &[["o", "?", "o"]],
            blink: None,
            every: TICKS_PER_FRAME,
            tints: &[WARNING_RGB],
        },
        Blocked => Def {
            fancy: &[["✕", "_", "✕"]],
            plain: &[["x", "_", "x"]],
            blink: None,
            every: TICKS_PER_FRAME,
            tints: &[DANGER_RGB],
        },
        // A flag that did not stop the call: amber with `!`.
        Flagged => Def {
            fancy: &[["◉", "!", "◉"]],
            plain: &[["o", "!", "o"]],
            blink: None,
            every: TICKS_PER_FRAME,
            tints: &[WARNING_RGB],
        },
        Done => Def {
            fancy: &[["◉", "◡", "◉"]],
            plain: &[["^", "_", "^"]],
            blink: None,
            every: TICKS_PER_FRAME,
            tints: &[ALLOW_RGB],
        },
    }
}

/// The face to show at `tick`. Pure. Tick 0 is always frame 0, never a blink.
fn pick(def: &Def, plain: bool, tick: u32) -> Face {
    if tick % BLINK_EVERY == BLINK_EVERY - 1
        && let Some((f, p)) = def.blink
    {
        return if plain { p } else { f };
    }
    let faces = if plain { def.plain } else { def.fancy };
    faces[(tick / def.every) as usize % faces.len()]
}

/// The face's three glyphs (left eye, mouth, right eye) for `state` at
/// `tick`, the ASCII twin when `plain`. Pure; every surface draws these.
pub fn face(state: WardenState, tick: u32, plain: bool) -> [&'static str; 3] {
    pick(&def(state), plain, tick)
}

/// The face's tint for `state` at `tick`: a theme role's dark value
/// (thinking steps between two greys once a second).
pub fn tint(state: WardenState, tick: u32) -> Rgb {
    let d = def(state);
    d.tints[(tick / d.every) as usize % d.tints.len()]
}

fn tinted(mode: ColorMode, text: &str, c: Rgb) -> String {
    format!("{}{text}{RESET}", fg(mode, c))
}

/// One 5-column row showing `state` at `tick`. Pure: reads no env. For reduced
/// motion the caller passes `tick = 0` (see [`reduced_motion`]).
pub fn strip(state: WardenState, tick: u32, mode: ColorMode) -> Frame {
    let plain = mode == ColorMode::None;
    let [l, m, r] = face(state, tick, plain);
    let row = if plain {
        format!(" {l}{m}{r} ")
    } else {
        tinted(mode, &format!(" {l}{m}{r} "), tint(state, tick))
    };
    Frame { rows: vec![row] }
}

/// A 3-row, 9-column visor showing `state` at `tick`. Pure: reads no env. For
/// reduced motion the caller passes `tick = 0` (see [`reduced_motion`]).
pub fn visor(state: WardenState, tick: u32, mode: ColorMode) -> Frame {
    let plain = mode == ColorMode::None;
    let [l, m, r] = face(state, tick, plain);
    if plain {
        return Frame {
            rows: vec![
                "+       +".into(),
                format!("  {l} {m} {r}  "),
                "+       +".into(),
            ],
        };
    }
    let box_rgb = if state == WardenState::Blocked {
        DANGER_RGB
    } else {
        SECONDARY_RGB
    };
    let boxc = |s: &str| tinted(mode, s, box_rgb);
    let face = tinted(mode, &format!("  {l} {m} {r}  "), tint(state, tick));
    Frame {
        rows: vec![boxc("▗       ▖"), face, boxc("▝       ▘")],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strip_ansi;
    use unicode_width::UnicodeWidthStr;

    const STATES: [WardenState; 9] = [
        WardenState::Idle,
        WardenState::Waiting,
        WardenState::Tool,
        WardenState::Sensor,
        WardenState::Ask,
        WardenState::Blocked,
        WardenState::Flagged,
        WardenState::Relaxed,
        WardenState::Done,
    ];
    const MODES: [ColorMode; 3] = [ColorMode::None, ColorMode::Ansi256, ColorMode::TrueColor];

    fn width(s: &str) -> usize {
        UnicodeWidthStr::width(strip_ansi(s).as_str())
    }

    fn rows(size: bool, s: WardenState, t: u32, m: ColorMode) -> Vec<String> {
        if size {
            visor(s, t, m).rows
        } else {
            strip(s, t, m).rows
        }
    }

    fn scanning(s: WardenState) -> bool {
        matches!(s, WardenState::Tool | WardenState::Sensor)
    }

    #[test]
    fn the_six_faces_and_their_ascii_twins() {
        let want = [
            (WardenState::Idle, " ◉_◉ ", " o_o "),
            (WardenState::Waiting, " ◌_◌ ", " ._. "),
            (WardenState::Tool, " _◉◉ ", " _oo "),
            (WardenState::Ask, " ◉?◉ ", " o?o "),
            (WardenState::Blocked, " ✕_✕ ", " x_x "),
            (WardenState::Done, " ◉◡◉ ", " ^_^ "),
            (WardenState::Flagged, " ◉!◉ ", " o!o "),
        ];
        for (s, fancy, plain) in want {
            assert_eq!(
                strip_ansi(&strip(s, 0, ColorMode::TrueColor).rows[0]),
                fancy
            );
            assert_eq!(strip(s, 0, ColorMode::None).rows[0], plain);
            // The 9x3 visor and the head's eye row draw the same glyphs.
            let [l, m, r] = face(s, 0, false);
            assert_eq!(
                strip_ansi(&visor(s, 0, ColorMode::TrueColor).rows[1]),
                format!("  {l} {m} {r}  ")
            );
        }
        assert_eq!(
            face(WardenState::Idle, BLINK_EVERY - 1, false),
            ["-", "_", "-"]
        );
        assert_eq!(
            face(WardenState::Idle, BLINK_EVERY - 1, true),
            ["-", "_", "-"]
        );
        // A sensor is working.
        for t in 0..48 {
            assert_eq!(
                strip(WardenState::Sensor, t, ColorMode::TrueColor),
                strip(WardenState::Tool, t, ColorMode::TrueColor)
            );
        }
    }

    #[test]
    fn without_colour_the_still_faces_differ() {
        let mut seen = std::collections::HashSet::new();
        for s in [
            WardenState::Idle,
            WardenState::Waiting,
            WardenState::Tool,
            WardenState::Ask,
            WardenState::Blocked,
            WardenState::Done,
            WardenState::Flagged,
        ] {
            assert!(
                seen.insert(strip(s, 0, ColorMode::None).rows[0].clone()),
                "{s:?}"
            );
        }
    }

    #[test]
    fn every_state_has_frames_in_both_sizes() {
        for s in STATES {
            for m in MODES {
                assert_eq!(strip(s, 0, m).rows.len(), 1, "{s:?}");
                assert_eq!(visor(s, 0, m).rows.len(), 3, "{s:?}");
            }
        }
    }

    #[test]
    fn widths_are_exact_and_stable_under_cjk() {
        for m in MODES {
            for (size, cols) in [(false, 5), (true, 9)] {
                for s in STATES {
                    for t in 0..(BLINK_EVERY * 2 + 20) {
                        for r in &rows(size, s, t, m) {
                            let plain = strip_ansi(r);
                            assert_eq!(width(r), cols, "{s:?} {t}");
                            assert_eq!(
                                UnicodeWidthStr::width_cjk(plain.as_str()),
                                cols,
                                "{s:?} {m:?} {t}: cjk width differs"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn plain_is_ascii_only() {
        for s in STATES {
            for t in 0..(BLINK_EVERY * 2) {
                for r in strip(s, t, ColorMode::None)
                    .rows
                    .iter()
                    .chain(&visor(s, t, ColorMode::None).rows)
                {
                    assert!(r.is_ascii(), "{r:?}");
                }
            }
        }
    }

    #[test]
    fn reduced_motion_env_parsing() {
        assert!(reduced_motion_from(|_| Some("1".into())));
        assert!(!reduced_motion_from(|_| Some("0".into())));
        assert!(!reduced_motion_from(|_| None));
    }

    #[test]
    fn tick_zero_is_the_rest_frame() {
        for s in STATES {
            for plain in [false, true] {
                let d = def(s);
                let faces = if plain { d.plain } else { d.fancy };
                assert_eq!(pick(&d, plain, 0), faces[0], "{s:?}");
            }
        }
    }

    #[test]
    fn idle_blinks_only_at_blink_tick_and_relaxed_matches() {
        for m in MODES {
            for size in [false, true] {
                let rest = rows(size, WardenState::Idle, 0, m);
                let blink = rows(size, WardenState::Idle, BLINK_EVERY - 1, m);
                assert_ne!(rest, blink, "{size} {m:?}");
                for t in 0..BLINK_EVERY * 3 {
                    let want = if t % BLINK_EVERY == BLINK_EVERY - 1 {
                        &blink
                    } else {
                        &rest
                    };
                    assert_eq!(&rows(size, WardenState::Idle, t, m), want, "{t}");
                    assert_eq!(
                        rows(size, WardenState::Relaxed, t, m),
                        rows(size, WardenState::Idle, t, m)
                    );
                }
            }
        }
        assert_eq!(
            visor(WardenState::Idle, BLINK_EVERY - 1, ColorMode::None).rows[1],
            "  - _ -  "
        );
    }

    #[test]
    fn working_scans_one_frame_per_six_ticks() {
        let at = |t| strip_ansi(&strip(WardenState::Tool, t, ColorMode::TrueColor).rows[0]);
        assert_eq!(at(0), " _◉◉ ");
        assert_eq!(at(5), " _◉◉ ");
        assert_eq!(at(6), " ◉_◉ ");
        assert_eq!(at(12), " ◉◉_ ");
        assert_eq!(at(18), " ◉_◉ ");
        assert_eq!(at(24), " _◉◉ ");
        assert_eq!(
            strip(WardenState::Tool, 12, ColorMode::None).rows[0],
            " oo_ "
        );
    }

    #[test]
    fn thinking_pulses_between_two_greys_once_a_second() {
        let s = WardenState::Waiting;
        assert_eq!(tint(s, 0), SECONDARY_RGB);
        assert_eq!(tint(s, 5), SECONDARY_RGB);
        assert_eq!(tint(s, 6), MUTED_RGB);
        assert_eq!(tint(s, 12), SECONDARY_RGB);
        // The glyphs hold; only the grey moves.
        assert_eq!(
            strip_ansi(&strip(s, 6, ColorMode::TrueColor).rows[0]),
            strip_ansi(&strip(s, 0, ColorMode::TrueColor).rows[0])
        );
        assert_ne!(
            strip(s, 6, ColorMode::TrueColor),
            strip(s, 0, ColorMode::TrueColor)
        );
    }

    #[test]
    fn colour_is_the_state() {
        assert_eq!(tint(WardenState::Idle, 0), SECONDARY_RGB);
        assert_eq!(tint(WardenState::Tool, 0), TEAL_RGB);
        assert_eq!(tint(WardenState::Ask, 0), WARNING_RGB);
        assert_eq!(tint(WardenState::Flagged, 0), WARNING_RGB);
        assert_eq!(tint(WardenState::Blocked, 0), DANGER_RGB);
        assert_eq!(tint(WardenState::Done, 0), ALLOW_RGB);
        let b = strip(WardenState::Blocked, 0, ColorMode::TrueColor).rows[0].clone();
        assert!(b.contains(&fg(ColorMode::TrueColor, DANGER_RGB)));
    }

    #[test]
    fn alerts_and_done_hold_still() {
        for s in [
            WardenState::Ask,
            WardenState::Blocked,
            WardenState::Flagged,
            WardenState::Done,
        ] {
            for m in MODES {
                for t in 0..BLINK_EVERY * 2 {
                    assert_eq!(strip(s, t, m), strip(s, 0, m));
                    assert_eq!(visor(s, t, m), visor(s, 0, m));
                }
            }
        }
    }

    #[test]
    fn every_glyph_is_narrow_or_neutral() {
        for s in STATES {
            for m in MODES {
                for size in [false, true] {
                    for t in 0..BLINK_EVERY * 2 {
                        for r in rows(size, s, t, m) {
                            let p = strip_ansi(&r);
                            assert_eq!(
                                UnicodeWidthStr::width(p.as_str()),
                                UnicodeWidthStr::width_cjk(p.as_str()),
                                "{p:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_glyph_is_in_the_allowed_set() {
        // Only glyphs JetBrains Mono and Menlo both draw: a new one must be
        // added to GLYPHS on purpose (and checked in both fonts).
        for s in STATES {
            for m in MODES {
                for t in 0..BLINK_EVERY * 2 {
                    for r in strip(s, t, m).rows.iter().chain(&visor(s, t, m).rows) {
                        for c in strip_ansi(r).chars() {
                            assert!(
                                c == ' ' || c.is_ascii_graphic() || GLYPHS.contains(c),
                                "{s:?} {t}: {c:?} is outside the allowed set"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn visor_glyphs_stay_in_fixed_columns() {
        for s in STATES {
            for m in MODES {
                for t in 0..BLINK_EVERY * 2 {
                    let v = visor(s, t, m).rows;
                    let mid: Vec<char> = strip_ansi(&v[1]).chars().collect();
                    assert_eq!(mid.len(), 9);
                    for k in [0, 1, 3, 5, 7, 8] {
                        assert_eq!(mid[k], ' ', "{s:?} {t}");
                    }
                    for k in [2, 4, 6] {
                        assert_ne!(mid[k], ' ', "{s:?} {t}");
                    }
                    if !scanning(s) {
                        assert_eq!(mid[2], mid[6]);
                    }
                }
            }
        }
    }

    #[test]
    fn strip_edges_are_spaces_and_eyes_fixed() {
        for s in STATES {
            for m in MODES {
                for t in 0..BLINK_EVERY * 2 {
                    let c: Vec<char> = strip_ansi(&strip(s, t, m).rows[0]).chars().collect();
                    assert_eq!(c.len(), 5);
                    assert_eq!((c[0], c[4]), (' ', ' '), "{s:?} {t}");
                    assert!(c[1..4].iter().all(|g| *g != ' '));
                    if !scanning(s) {
                        assert_eq!(c[1], c[3]);
                    }
                }
            }
        }
    }

    #[test]
    fn visor_frame_is_fixed_and_blocked_tints_it() {
        let v = visor(WardenState::Idle, 0, ColorMode::TrueColor).rows;
        assert_eq!(strip_ansi(&v[0]), "▗       ▖");
        assert_eq!(strip_ansi(&v[1]), "  ◉ _ ◉  ");
        assert_eq!(strip_ansi(&v[2]), "▝       ▘");
        let b = visor(WardenState::Blocked, 0, ColorMode::TrueColor).rows;
        assert_eq!(strip_ansi(&b[1]), "  ✕ _ ✕  ");
        let plain = visor(WardenState::Idle, 0, ColorMode::None).rows;
        assert_eq!(plain, ["+       +", "  o _ o  ", "+       +"]);
        assert!(b[0].contains(&fg(ColorMode::TrueColor, DANGER_RGB)));
        assert!(b[2].contains(&fg(ColorMode::TrueColor, DANGER_RGB)));
        assert!(!v[0].contains(&fg(ColorMode::TrueColor, DANGER_RGB)));
    }

    #[test]
    fn no_control_chars_besides_colour_escapes() {
        for s in STATES {
            for m in MODES {
                for t in 0..BLINK_EVERY + 10 {
                    for r in strip(s, t, m).rows.iter().chain(&visor(s, t, m).rows) {
                        assert!(!strip_ansi(r).chars().any(char::is_control), "{r:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn tick_wraparound_does_not_panic() {
        for s in STATES {
            for m in MODES {
                for t in [u32::MAX - 1, u32::MAX] {
                    let _ = strip(s, t, m);
                    let _ = visor(s, t, m);
                    let _ = tint(s, t);
                }
            }
        }
    }
}
