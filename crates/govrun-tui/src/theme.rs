//! The one palette: every colour GovRun draws is named here,
//! once, with its dark-theme and light-theme value. Three text tones
//! (text, secondary, muted), three state colours (allow, ask, block), one
//! brand accent for the header's `◆`, and the few greys structure needs
//! (the input's frame, a card, the selected row's band).
//!
//! Screens draw with the dark values, which are also each role's name:
//! [`themed`] swaps a dark value for its light one while the light theme
//! is on. The theme is chosen once per process ([`set_light`]) from
//! `[ui] theme` in the user config (`govrun_core::config::light_theme`).

use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::style::Color;

/// One colour role: its value on a dark terminal and on a light one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Role {
    pub dark: (u8, u8, u8),
    pub light: (u8, u8, u8),
}

const fn role(dark: (u8, u8, u8), light: (u8, u8, u8)) -> Role {
    Role { dark, light }
}

/// Body text: prose, tool names, the user's lines.
pub const TEXT_ROLE: Role = role((0xe8, 0xee, 0xf5), (0x1b, 0x21, 0x29));
/// Labels, targets, counts, model names.
pub const SECONDARY_ROLE: Role = role((0xb4, 0xc0, 0xcc), (0x3d, 0x47, 0x52));
/// Hints, rules, times, footers.
pub const MUTED_ROLE: Role = role((0x7a, 0x87, 0x97), (0x66, 0x71, 0x7e));
/// The brighter gray a running tool row's dot pulses to (the other gray
/// is [`MUTED_ROLE`]).
pub const PULSE_ROLE: Role = role((0xa6, 0xb1, 0xbd), (0x4a, 0x55, 0x61));
/// The brand mark (the header's `◆`), once per screen: a cool steel blue,
/// told apart from the text tone in both palettes.
pub const ACCENT_ROLE: Role = role((0xbc, 0xd4, 0xf0), (0x1f, 0x4e, 0x79));
/// Allowed calls and diff additions.
pub const ALLOW_ROLE: Role = role((0x10, 0xb9, 0x81), (0x0b, 0x7a, 0x55));
/// Asks waiting for a person.
pub const ASK_ROLE: Role = role((0xf5, 0x9e, 0x0b), (0x9c, 0x5f, 0x00));
/// Blocked calls, errors and diff removals.
pub const BLOCK_ROLE: Role = role((0xef, 0x44, 0x44), (0xc2, 0x2a, 0x2a));
/// The input's frame and the launcher's tile frames.
pub const BORDER_ROLE: Role = role((0x1f, 0x24, 0x2b), (0xcf, 0xd5, 0xdc));
/// Under the drawer, lists and overlays only.
pub const CARD_ROLE: Role = role((0x0f, 0x12, 0x16), (0xf3, 0xf5, 0xf8));
/// Under the selected row only.
pub const SELECTED_ROLE: Role = role((0x16, 0x1a, 0x1f), (0xe6, 0xea, 0xef));
/// Text on a filled state colour (the ask strip's choice), and the
/// reference background of a dark terminal for the contrast check.
pub const ON_STATE_ROLE: Role = role((0x0d, 0x11, 0x17), (0xfb, 0xfc, 0xfd));

/// Every role, for [`themed`] and the contrast check.
pub const ROLES: [Role; 12] = [
    TEXT_ROLE,
    SECONDARY_ROLE,
    MUTED_ROLE,
    PULSE_ROLE,
    ACCENT_ROLE,
    ALLOW_ROLE,
    ASK_ROLE,
    BLOCK_ROLE,
    BORDER_ROLE,
    CARD_ROLE,
    SELECTED_ROLE,
    ON_STATE_ROLE,
];

/// The colours of the retired sea creatures (children now show
/// as Guardians): [`AMBER`] still tags a decision-model call and
/// [`SEA_ROLE`] is the Guardian's one teal ([`TEAL_ROLE`]). Light values
/// are deeper so small glyphs keep their shape on white.
pub const CORAL_ROLE: Role = role((0xff, 0x8a, 0x75), (0xc2, 0x41, 0x2d));
/// Bubbles.
pub const BUBBLE_ROLE: Role = role((0x67, 0xe8, 0xf9), (0x0e, 0x74, 0x90));
/// The minnow.
pub const SEA_ROLE: Role = role((0x2d, 0xd4, 0xbf), (0x0f, 0x76, 0x6e));
/// The fish's body.
pub const GOLD_ROLE: Role = role((0xfa, 0xcc, 0x15), (0xa1, 0x62, 0x07));
/// The fish's tail and nose.
pub const AMBER_ROLE: Role = role((0xfb, 0x92, 0x3c), (0xc2, 0x41, 0x0c));
/// The jellyfish's bell.
pub const VIOLET_ROLE: Role = role((0xa7, 0x8b, 0xfa), (0x6d, 0x28, 0xd9));
/// The jellyfish's glow and tentacles.
pub const ORCHID_ROLE: Role = role((0xf0, 0xab, 0xfc), (0xa2, 0x1c, 0xaf));
/// The octopus.
pub const MAGENTA_ROLE: Role = role((0xe8, 0x79, 0xf9), (0x86, 0x19, 0x8f));
/// The whale.
pub const DEEP_ROLE: Role = role((0x3b, 0x82, 0xf6), (0x1d, 0x4e, 0xd8));

/// The Guardian's one teal: its working face and its visor while a tool
/// runs (the named accent; [`ACCENT_ROLE`] is the `◆`'s steel
/// blue).
pub const TEAL_ROLE: Role = SEA_ROLE;

/// Every creature role, for [`themed`].
pub const CREATURE_ROLES: [Role; 9] = [
    CORAL_ROLE,
    BUBBLE_ROLE,
    SEA_ROLE,
    GOLD_ROLE,
    AMBER_ROLE,
    VIOLET_ROLE,
    ORCHID_ROLE,
    MAGENTA_ROLE,
    DEEP_ROLE,
];

const fn rgb(r: Role) -> Color {
    Color::Rgb(r.dark.0, r.dark.1, r.dark.2)
}

pub const TEXT: Color = rgb(TEXT_ROLE);
pub const SECONDARY: Color = rgb(SECONDARY_ROLE);
pub const MUTED: Color = rgb(MUTED_ROLE);
pub const PULSE: Color = rgb(PULSE_ROLE);
pub const ACCENT: Color = rgb(ACCENT_ROLE);
pub const ALLOW: Color = rgb(ALLOW_ROLE);
pub const ASK: Color = rgb(ASK_ROLE);
pub const BLOCK: Color = rgb(BLOCK_ROLE);
pub const BORDER: Color = rgb(BORDER_ROLE);
pub const BG_CARD: Color = rgb(CARD_ROLE);
pub const BG_SELECTED: Color = rgb(SELECTED_ROLE);
pub const ON_STATE: Color = rgb(ON_STATE_ROLE);
pub const CORAL: Color = rgb(CORAL_ROLE);
pub const BUBBLE: Color = rgb(BUBBLE_ROLE);
pub const SEA: Color = rgb(SEA_ROLE);
pub const GOLD: Color = rgb(GOLD_ROLE);
pub const AMBER: Color = rgb(AMBER_ROLE);
pub const VIOLET: Color = rgb(VIOLET_ROLE);
pub const ORCHID: Color = rgb(ORCHID_ROLE);
pub const MAGENTA: Color = rgb(MAGENTA_ROLE);
pub const DEEP: Color = rgb(DEEP_ROLE);
pub const TEAL: Color = rgb(TEAL_ROLE);

/// The small tag on a call the decision model scored or answered, in the
/// amber role; `[d]` where there is no colour.
pub const fn decision_tag(color: bool) -> &'static str {
    if color { "d" } else { "[d]" }
}

/// The muted tag on a tool row that put an image into the context, and
/// on a vision model in the picker.
pub const fn image_tag(color: bool) -> &'static str {
    if color { "img" } else { "[img]" }
}

/// The legend line for [`decision_tag`].
pub const DECISION_TAG_LEGEND: &str = "d  checked by the decision model";
/// The whale's eye: white on the whale's own blue in both themes (never
/// swapped, it sits on a painted cell).
pub const FOAM: Color = Color::Rgb(0xf8, 0xfa, 0xfc);

/// The Guardian's head (the 4-row block face and the launcher's): the
/// shell carries no state, the visor does. The shell and its antennae in
/// the secondary grey of the theme `light` asks for.
pub const fn guardian_shell_rgb(light: bool) -> (u8, u8, u8) {
    if light {
        SECONDARY_ROLE.light
    } else {
        SECONDARY_ROLE.dark
    }
}

/// The visor (the painted row behind the eyes), the head's one coloured
/// surface, per state: grey at rest and thinking, teal working, amber on
/// an ask or a flag, red blocked, green done. Dark values are deep enough
/// for the near-white eyes; light values are pale so the eyes in the text
/// tone stay readable.
pub const VISOR_REST_ROLE: Role = role((0x20, 0x23, 0x2b), (0xe6, 0xea, 0xef));
pub const VISOR_WORK_ROLE: Role = role((0x0f, 0x5e, 0x58), (0xcc, 0xf4, 0xee));
pub const VISOR_ASK_ROLE: Role = role((0x7a, 0x4a, 0x00), (0xfd, 0xeb, 0xc0));
pub const VISOR_BLOCK_ROLE: Role = role((0x8b, 0x1c, 0x1c), (0xfc, 0xdc, 0xdc));
pub const VISOR_DONE_ROLE: Role = role((0x06, 0x5f, 0x46), (0xcf, 0xf3, 0xe2));

/// The visor role for `state`.
pub const fn visor_role(state: govrun_mascot::WardenState) -> Role {
    use govrun_mascot::WardenState as W;
    match state {
        W::Idle | W::Relaxed | W::Waiting => VISOR_REST_ROLE,
        W::Tool | W::Sensor => VISOR_WORK_ROLE,
        W::Ask | W::Flagged => VISOR_ASK_ROLE,
        W::Blocked => VISOR_BLOCK_ROLE,
        W::Done => VISOR_DONE_ROLE,
    }
}

/// [`visor_role`] in the theme `light` asks for.
pub const fn guardian_visor_rgb(state: govrun_mascot::WardenState, light: bool) -> (u8, u8, u8) {
    let r = visor_role(state);
    if light { r.light } else { r.dark }
}

/// The eyes on the visor: near-white on the dark theme (thinking pulses
/// them to the secondary grey once a second), the text tone on light.
pub fn guardian_eyes_rgb(
    state: govrun_mascot::WardenState,
    tick: u32,
    light: bool,
) -> (u8, u8, u8) {
    if light {
        return TEXT_ROLE.light;
    }
    match state {
        govrun_mascot::WardenState::Waiting
            if govrun_mascot::tint(state, tick) != SECONDARY_ROLE.dark =>
        {
            SECONDARY_ROLE.dark
        }
        _ => GUARDIAN_EYES_RGB,
    }
}

/// An `(r, g, b)` as a colour, for the head's cells.
pub const fn rgb_colour(c: (u8, u8, u8)) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

/// The guardian's eyes on the dark visor.
pub const GUARDIAN_EYES_RGB: (u8, u8, u8) = (0xea, 0xf8, 0xff);

/// The terminal's own default colour (nothing painted).
pub const DEFAULT: Color = Color::Reset;
/// System colour 7 (white): text on the 16-colour selection band.
pub const SYSTEM_WHITE: Color = Color::Indexed(7);
/// System colour 8 (bright black): the near-black greys at 16 colours.
pub const SYSTEM_BRIGHT_BLACK: Color = Color::Indexed(8);

/// The CLI's plain lines (summaries, flags, the exit lines) at the 16
/// system colours, one escape per state; the end of every painted run.
pub const SGR_RESET: &str = "\x1b[0m";
/// An allowed call.
pub const SGR_ALLOW: &str = "\x1b[32m";
/// An ask, a medium flag.
pub const SGR_ASK: &str = "\x1b[33m";
/// A block, a high flag.
pub const SGR_BLOCK: &str = "\x1b[31m";
/// A critical flag.
pub const SGR_BLOCK_BOLD: &str = "\x1b[1;31m";
/// A heading: bold in the terminal's own foreground, the text tone (the
/// accent is the header's `◆` alone).
pub const SGR_HEADING: &str = "\x1b[1m";

/// How a mascot cell's colour is drawn: as the mascot paints it on the
/// dark theme; on the light theme its greys would vanish on white, so a
/// foreground takes the text tone, a state tint (a role's dark value)
/// its role's light value, and a background is dropped (`None`).
pub fn mascot_colour(c: Color, foreground: bool, light: bool) -> Option<Color> {
    match (light, foreground) {
        (false, _) => Some(c),
        (true, true) => Some(match c {
            Color::Rgb(r, g, b) if light_rgb((r, g, b)).is_some() => themed_in(c, true),
            _ => themed_in(TEXT, true),
        }),
        (true, false) => None,
    }
}

/// The light reference background for the contrast check: a plain
/// light terminal.
pub const LIGHT_BACKGROUND: (u8, u8, u8) = (0xff, 0xff, 0xff);

static LIGHT: AtomicBool = AtomicBool::new(false);

/// Chooses the light theme (`true`) or the dark one for this process.
pub fn set_light(on: bool) {
    LIGHT.store(on, Ordering::Relaxed);
}

/// True while the light theme is on.
pub fn light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// `rgb`'s light value when it is a role's dark value, else `None`.
pub fn light_rgb(rgb: (u8, u8, u8)) -> Option<(u8, u8, u8)> {
    ROLES
        .iter()
        .chain(CREATURE_ROLES.iter())
        .find(|r| r.dark == rgb)
        .map(|r| r.light)
}

/// `c` in the theme `light` asks for: a role's dark value swaps for its
/// light one; anything else (the mascot's own colours, no colour) is left.
pub fn themed_in(c: Color, light: bool) -> Color {
    match c {
        Color::Rgb(r, g, b) if light => match light_rgb((r, g, b)) {
            Some((r, g, b)) => Color::Rgb(r, g, b),
            None => c,
        },
        _ => c,
    }
}

/// [`themed_in`] for this process's theme.
pub fn themed(c: Color) -> Color {
    themed_in(c, light())
}

/// `c` one shade dimmer in the theme `light` asks for: themed, then a
/// third of the way to the terminal's background (black on dark, white on
/// light). A settled creature on the agents strip; a colour, never the
/// `dim` attribute.
pub fn shade_in(c: Color, light: bool) -> Color {
    match themed_in(c, light) {
        Color::Rgb(r, g, b) => {
            let to = if light { 255.0 } else { 0.0 };
            let mix = |v: u8| (f64::from(v) + (to - f64::from(v)) / 3.0).round() as u8;
            Color::Rgb(mix(r), mix(g), mix(b))
        }
        other => other,
    }
}

/// A simple luminance on the 0 to 255 scale (Rec. 709 weights on the
/// stored values, no gamma): enough to tell a tone from its background.
pub fn luminance(rgb: (u8, u8, u8)) -> f64 {
    0.2126 * f64::from(rgb.0) + 0.7152 * f64::from(rgb.1) + 0.0722 * f64::from(rgb.2)
}

/// The least luminance difference a text tone keeps from its background,
/// in both palettes.
pub const TEXT_CONTRAST: f64 = 100.0;
/// The least a state colour keeps.
pub const STATE_CONTRAST: f64 = 60.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb_dark(r: Role) -> Color {
        Color::Rgb(r.dark.0, r.dark.1, r.dark.2)
    }

    #[test]
    fn every_text_tone_stands_off_its_background_in_both_palettes() {
        let dark_bg = luminance(ON_STATE_ROLE.dark);
        let light_bg = luminance(LIGHT_BACKGROUND);
        for (name, r) in [
            ("text", TEXT_ROLE),
            ("secondary", SECONDARY_ROLE),
            ("muted", MUTED_ROLE),
            ("accent", ACCENT_ROLE),
        ] {
            let d = (luminance(r.dark) - dark_bg).abs();
            let l = (luminance(r.light) - light_bg).abs();
            assert!(d > TEXT_CONTRAST, "{name} dark: {d:.0}");
            assert!(l > TEXT_CONTRAST, "{name} light: {l:.0}");
        }
        for (name, r) in [
            ("allow", ALLOW_ROLE),
            ("ask", ASK_ROLE),
            ("block", BLOCK_ROLE),
        ] {
            let d = (luminance(r.dark) - dark_bg).abs();
            let l = (luminance(r.light) - light_bg).abs();
            assert!(d > STATE_CONTRAST, "{name} dark: {d:.0}");
            assert!(l > STATE_CONTRAST, "{name} light: {l:.0}");
        }
        // The creatures keep their shape on both backgrounds, and no
        // creature colour is a role's (it would swap to that role's light
        // value instead of its own).
        for r in CREATURE_ROLES {
            let d = (luminance(r.dark) - dark_bg).abs();
            let l = (luminance(r.light) - light_bg).abs();
            assert!(d > STATE_CONTRAST, "creature dark {:?}: {d:.0}", r.dark);
            assert!(l > STATE_CONTRAST, "creature light {:?}: {l:.0}", r.light);
            assert!(ROLES.iter().all(|x| x.dark != r.dark), "{:?}", r.dark);
            // One shade dimmer (a settled creature) still stands off.
            let rgb = |c: Color| match c {
                Color::Rgb(r, g, b) => (r, g, b),
                other => panic!("{other:?}"),
            };
            let sd = (luminance(rgb(shade_in(rgb_dark(r), false))) - dark_bg).abs();
            let sl = (luminance(rgb(shade_in(rgb_dark(r), true))) - light_bg).abs();
            assert!(sd > STATE_CONTRAST, "shaded dark {:?}: {sd:.0}", r.dark);
            assert!(sl > STATE_CONTRAST, "shaded light {:?}: {sl:.0}", r.light);
        }
        // The tones keep their order: text strongest, muted weakest.
        for bg_light in [false, true] {
            let pick = |r: Role| {
                let (v, bg) = if bg_light {
                    (r.light, luminance(LIGHT_BACKGROUND))
                } else {
                    (r.dark, dark_bg)
                };
                (luminance(v) - bg).abs()
            };
            assert!(pick(TEXT_ROLE) > pick(SECONDARY_ROLE));
            assert!(pick(SECONDARY_ROLE) > pick(MUTED_ROLE));
        }
    }

    #[test]
    fn the_accent_is_its_own_colour_and_the_mascot_reads_on_light() {
        assert_ne!(ACCENT_ROLE.dark, TEXT_ROLE.dark);
        assert_ne!(ACCENT_ROLE.light, TEXT_ROLE.light);
        // Told apart from the text tone by eye, not one step away.
        let apart = |a: (u8, u8, u8), b: (u8, u8, u8)| {
            a.0.abs_diff(b.0) as u32 + a.1.abs_diff(b.1) as u32 + a.2.abs_diff(b.2) as u32
        };
        assert!(apart(ACCENT_ROLE.dark, TEXT_ROLE.dark) >= 60);
        assert!(apart(ACCENT_ROLE.light, TEXT_ROLE.light) >= 60);
        let grey = Color::Rgb(172, 179, 192);
        assert_eq!(mascot_colour(grey, true, false), Some(grey));
        assert_eq!(mascot_colour(grey, false, false), Some(grey));
        let (r, g, b) = TEXT_ROLE.light;
        assert_eq!(mascot_colour(grey, true, true), Some(Color::Rgb(r, g, b)));
        assert_eq!(mascot_colour(grey, false, true), None);
    }

    #[test]
    fn every_face_tint_is_a_role_in_both_themes() {
        use govrun_mascot::WardenState as W;
        let want = [
            (W::Idle, SECONDARY_ROLE),
            (W::Waiting, SECONDARY_ROLE),
            (W::Tool, TEAL_ROLE),
            (W::Sensor, TEAL_ROLE),
            (W::Ask, ASK_ROLE),
            (W::Flagged, ASK_ROLE),
            (W::Blocked, BLOCK_ROLE),
            (W::Done, ALLOW_ROLE),
        ];
        for (s, r) in want {
            let c = rgb_colour(govrun_mascot::tint(s, 0));
            assert_eq!(c, rgb_colour(r.dark), "{s:?}");
            assert_eq!(mascot_colour(c, true, false), Some(c));
            assert_eq!(
                mascot_colour(c, true, true),
                Some(rgb_colour(r.light)),
                "{s:?}"
            );
        }
        // Thinking's second grey is the muted role.
        assert_eq!(govrun_mascot::tint(W::Waiting, 6), MUTED_ROLE.dark);
        // The visor: grey at rest and thinking, then one state colour each,
        // lighter on the light theme; the shell is grey in both.
        assert_eq!(visor_role(W::Idle), VISOR_REST_ROLE);
        assert_eq!(visor_role(W::Waiting), VISOR_REST_ROLE);
        assert_eq!(visor_role(W::Tool), VISOR_WORK_ROLE);
        assert_eq!(visor_role(W::Ask), VISOR_ASK_ROLE);
        assert_eq!(visor_role(W::Blocked), VISOR_BLOCK_ROLE);
        assert_eq!(visor_role(W::Done), VISOR_DONE_ROLE);
        for r in [
            VISOR_REST_ROLE,
            VISOR_WORK_ROLE,
            VISOR_ASK_ROLE,
            VISOR_BLOCK_ROLE,
            VISOR_DONE_ROLE,
        ] {
            // The eyes read on every visor: near-white on dark, the text
            // tone on light.
            let d = (luminance(GUARDIAN_EYES_RGB) - luminance(r.dark)).abs();
            let l = (luminance(TEXT_ROLE.light) - luminance(r.light)).abs();
            assert!(d > TEXT_CONTRAST, "{:?}: {d:.0}", r.dark);
            assert!(l > TEXT_CONTRAST, "{:?}: {l:.0}", r.light);
        }
        assert_eq!(guardian_shell_rgb(false), SECONDARY_ROLE.dark);
        assert_eq!(guardian_shell_rgb(true), SECONDARY_ROLE.light);
        assert_eq!(guardian_eyes_rgb(W::Ask, 0, true), TEXT_ROLE.light);
        assert_eq!(guardian_eyes_rgb(W::Idle, 0, false), GUARDIAN_EYES_RGB);
        assert_eq!(guardian_eyes_rgb(W::Waiting, 6, false), SECONDARY_ROLE.dark);
    }

    #[test]
    fn themed_swaps_roles_only_and_only_in_light() {
        assert_eq!(themed_in(MUTED, false), MUTED);
        let (r, g, b) = MUTED_ROLE.light;
        assert_eq!(themed_in(MUTED, true), Color::Rgb(r, g, b));
        let other = Color::Rgb(1, 2, 3);
        assert_eq!(themed_in(other, true), other);
        assert_eq!(themed_in(DEFAULT, true), DEFAULT);
        // No light value is another role's dark value: one pass is final.
        for r in ROLES {
            assert!(light_rgb(r.light).is_none(), "{r:?}");
        }
        // Every role is its own colour in each palette.
        for (i, a) in ROLES.iter().enumerate() {
            for b in &ROLES[i + 1..] {
                assert_ne!(a.dark, b.dark);
                assert_ne!(a.light, b.light);
            }
        }
    }
}
