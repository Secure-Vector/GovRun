//! The 16-colour fallback: terminals that report 16 colours get every
//! theme colour mapped to the nearest of the 16 system colours (one small
//! table, looked up per colour, nothing allocated). The functions live
//! with the one capability decision in `govrun_mascot::TermCaps`.

pub use govrun_mascot::{SYSTEM16, nearest16, nearest256, sixteen_colors, xterm256_rgb};

use ratatui::style::Color;

/// `c` at 16 colours: RGB and the 256-colour indexes above 15 map to the
/// nearest system colour; the rest is left.
pub fn to_system16(c: Color) -> Color {
    match c {
        Color::Rgb(r, g, b) => Color::Indexed(nearest16((r, g, b))),
        Color::Indexed(i) if i > 15 => Color::Indexed(nearest16(xterm256_rgb(i))),
        other => other,
    }
}

/// The colour an SGR `38`/`48` sequence names from `rest` (the parameters
/// after the 38 or 48), and how many of them it used: `2;r;g;b` (24-bit),
/// `5;n` (an index); `None` for anything else.
pub fn sgr_color(rest: &[u8]) -> Option<(Color, usize)> {
    match rest {
        [2, r, g, b, ..] => Some((Color::Rgb(*r, *g, *b), 4)),
        [5, n, ..] => Some((Color::Indexed(*n), 2)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_colours_map_to_sensible_system_colours() {
        assert_eq!(nearest16((0xef, 0x44, 0x44)), 9, "danger red → bright red");
        assert_eq!(nearest16((0x10, 0xb9, 0x81)), 2, "success → green");
        assert_eq!(nearest16((0xee, 0xf2, 0xf7)), 15, "text → bright white");
        assert_eq!(nearest16((0x7f, 0x8a, 0x97)), 8, "muted → bright black");
        assert_eq!(nearest16((0x12, 0x17, 0x1e)), 0, "card → black");
        assert_eq!(xterm256_rgb(73), (95, 175, 175));
        assert_eq!(nearest16(xterm256_rgb(73)), 6, "accent teal → cyan");
        assert_eq!(to_system16(Color::Rgb(0xef, 0x44, 0x44)), Color::Indexed(9));
        assert_eq!(to_system16(Color::Indexed(3)), Color::Indexed(3));
        assert_eq!(sgr_color(&[2, 1, 2, 3]), Some((Color::Rgb(1, 2, 3), 4)));
        assert_eq!(sgr_color(&[5, 7]), Some((Color::Indexed(7), 2)));
        assert_eq!(sgr_color(&[9]), None);
    }

    #[test]
    fn sixteen_colours_only_where_the_terminal_says_so() {
        let e = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(sixteen_colors(&e(&[("TERM", "linux")])));
        assert!(sixteen_colors(&e(&[("TERM", "xterm")])));
        assert!(!sixteen_colors(&e(&[("TERM", "xterm-256color")])));
        assert!(!sixteen_colors(&e(&[
            ("TERM", "xterm"),
            ("COLORTERM", "truecolor")
        ])));
        assert!(!sixteen_colors(&e(&[("TERM", "linux"), ("NO_COLOR", "1")])));
        assert!(!sixteen_colors(&e(&[("TERM", "dumb")])));
    }
}
