//! The Guardian through terminal image protocols (Kitty graphics, iTerm2
//! inline images). Block art stays the fallback everywhere else.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::{MINI_FRAME_COLS, MINI_FRAME_ROWS};

/// Embedded image width in pixels: the 14x6 cell box at a 1:2 cell aspect.
pub const IMAGE_WIDTH: usize = 196;
/// Embedded image height in pixels.
pub const IMAGE_HEIGHT: usize = 168;

/// The Guardian's head (grey shell, teal visor, the done smile) on a
/// transparent 196x168 RGBA canvas: the turn-ended notice's icon and the
/// image renderers' Guardian. Image mode does not blink. Regenerate with
/// `cargo run -p govrun-mascot --example gen_png`.
pub const GUARDIAN_PNG: &[u8] = include_bytes!("../assets/guardian.png");

/// The same head with an amber visor and `?`: the approval notice's icon
/// where a notice carries its own (Linux, Windows).
pub const GUARDIAN_ASK_PNG: &[u8] = include_bytes!("../assets/guardian-ask.png");

/// The teal head as a macOS icon (16 to 512 px), the desktop
/// notification's icon on macOS (one per applet, so every notice there
/// shows it). Built from the example's square `guardian-512.png`: `sips`
/// to each size, then `iconutil -c icns`.
pub const GUARDIAN_ICNS: &[u8] = include_bytes!("../assets/guardian.icns");

/// Kitty image id used for the Guardian, stable so a redraw replaces the
/// image in place.
pub const KITTY_IMAGE_ID: u32 = 7471;
/// Kitty placement id used together with `KITTY_IMAGE_ID`.
pub const KITTY_PLACEMENT_ID: u32 = 1;
/// Kitty payload chunk size, per the graphics protocol.
pub const KITTY_CHUNK: usize = 4096;

/// How the Guardian is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renderer {
    /// Kitty graphics protocol (kitty, Ghostty, WezTerm).
    Kitty,
    /// iTerm2 inline images.
    Iterm2,
    /// Unicode block art, any terminal.
    Blocks,
}

impl Renderer {
    /// The `doctor` label: `blocks (default)`, `image (kitty)` or `image (iterm2)`.
    pub fn label(self) -> &'static str {
        match self {
            Renderer::Kitty => "image (kitty)",
            Renderer::Iterm2 => "image (iterm2)",
            Renderer::Blocks => "blocks (default)",
        }
    }

    /// True for the image protocols.
    pub fn is_image(self) -> bool {
        self != Renderer::Blocks
    }
}

/// Picks the renderer from environment lookups. The rendered Guardian is
/// the default where the terminal supports it: the kitty protocol
/// (`KITTY_WINDOW_ID`, `TERM_PROGRAM` ghostty or WezTerm, `TERM`
/// xterm-kitty*) or iTerm2 inline images (`TERM_PROGRAM` iTerm.app,
/// `LC_TERMINAL` iTerm2); block art everywhere else. `GOVRUN_MASCOT`
/// overrides: `blocks` forces block art, `image` asks for the image (still
/// block art where no protocol is found), `off` means no bot (`None`). Off
/// a terminal, or with `NO_COLOR` set, image protocols are never chosen.
/// Pure: the caller supplies the lookup.
pub fn detect_from(env: &dyn Fn(&str) -> Option<String>, tty: bool) -> Option<Renderer> {
    let is = |k: &str, v: &str| env(k).is_some_and(|x| x == v);
    let forced = env("GOVRUN_MASCOT").map(|v| v.trim().to_ascii_lowercase());
    match forced.as_deref() {
        Some("off") => return None,
        Some("blocks") => return Some(Renderer::Blocks),
        // `image`, unset or anything else: the image where supported.
        _ => {}
    }
    let no_color = env("NO_COLOR").is_some_and(|v| !v.is_empty());
    if !tty || no_color {
        return Some(Renderer::Blocks);
    }
    let kitty = env("KITTY_WINDOW_ID").is_some()
        || is("TERM_PROGRAM", "ghostty")
        || is("TERM_PROGRAM", "WezTerm")
        || env("TERM").is_some_and(|t| t.starts_with("xterm-kitty"));
    let iterm = is("TERM_PROGRAM", "iTerm.app") || is("LC_TERMINAL", "iTerm2");
    Some(if kitty {
        Renderer::Kitty
    } else if iterm {
        Renderer::Iterm2
    } else {
        Renderer::Blocks
    })
}

/// `detect_from` with the process environment and whether stdout is a tty.
pub fn detect() -> Option<Renderer> {
    use std::io::IsTerminal;
    detect_from(&|k| std::env::var(k).ok(), std::io::stdout().is_terminal())
}

/// Kitty graphics: transmit and display `png` as image `KITTY_IMAGE_ID`,
/// placement `KITTY_PLACEMENT_ID`, over 14 columns by 6 rows, without moving
/// the cursor (`C=1`) and without terminal replies (`q=2`). Sending it again
/// with the same ids replaces the image in place. The
/// base64 payload goes in 4096-byte chunks, `m=1` on all but the last.
pub fn kitty_sequence(png: &[u8]) -> String {
    let payload = STANDARD.encode(png);
    let chunks: Vec<&str> = payload
        .as_bytes()
        .chunks(KITTY_CHUNK)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect();
    let mut out = String::with_capacity(payload.len() + chunks.len() * 16 + 64);
    for (n, chunk) in chunks.iter().enumerate() {
        let more = u8::from(n + 1 < chunks.len());
        if n == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,f=100,i={KITTY_IMAGE_ID},p={KITTY_PLACEMENT_ID},c={MINI_FRAME_COLS},r={MINI_FRAME_ROWS},C=1,q=2,m={more};{chunk}\x1b\\"
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
        }
    }
    out
}

/// Kitty graphics: delete the Guardian image and its placements.
pub fn kitty_delete() -> String {
    format!("\x1b_Ga=d,d=I,i={KITTY_IMAGE_ID},q=2\x1b\\")
}

/// iTerm2 inline image: one OSC 1337 sequence, BEL terminated, sized to 14
/// columns by 6 rows.
pub fn iterm2_sequence(png: &[u8]) -> String {
    format!(
        "\x1b]1337;File=inline=1;size={};width={MINI_FRAME_COLS};height={MINI_FRAME_ROWS};preserveAspectRatio=1:{}\x07",
        png.len(),
        STANDARD.encode(png)
    )
}

/// The escape sequence that draws the Guardian image at the cursor for
/// `renderer`, leaving the cursor where it was. It first reserves the six
/// rows (so drawing never scrolls away from the saved position). Empty for
/// block art or when `tty` is false: an image is never written to a pipe.
pub fn image_prefix(renderer: Renderer, tty: bool) -> String {
    if !tty {
        return String::new();
    }
    let image = match renderer {
        Renderer::Kitty => kitty_sequence(GUARDIAN_PNG),
        Renderer::Iterm2 => iterm2_sequence(GUARDIAN_PNG),
        Renderer::Blocks => return String::new(),
    };
    let rows = MINI_FRAME_ROWS;
    format!("{}\x1b[{rows}A\r\x1b7{image}\x1b8", "\n".repeat(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn detect_env(pairs: &[(&str, &str)], tty: bool) -> Option<Renderer> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        detect_from(&|k| map.get(k).cloned(), tty)
    }

    #[test]
    fn detect_maps_the_environment() {
        use Renderer::*;
        let img = ("GOVRUN_MASCOT", "image");
        // The image by default where the terminal supports it, block art
        // elsewhere.
        assert_eq!(detect_env(&[("KITTY_WINDOW_ID", "1")], true), Some(Kitty));
        assert_eq!(
            detect_env(&[("TERM_PROGRAM", "ghostty")], true),
            Some(Kitty)
        );
        assert_eq!(
            detect_env(&[("TERM_PROGRAM", "WezTerm")], true),
            Some(Kitty)
        );
        assert_eq!(detect_env(&[("TERM", "xterm-kitty")], true), Some(Kitty));
        assert_eq!(
            detect_env(&[("TERM_PROGRAM", "iTerm.app")], true),
            Some(Iterm2)
        );
        assert_eq!(detect_env(&[("LC_TERMINAL", "iTerm2")], true), Some(Iterm2));
        assert_eq!(
            detect_env(&[("TERM_PROGRAM", "Apple_Terminal")], true),
            Some(Blocks)
        );
        assert_eq!(detect_env(&[], true), Some(Blocks));
        // GOVRUN_MASCOT overrides in both directions.
        assert_eq!(
            detect_env(
                &[("GOVRUN_MASCOT", "blocks"), ("TERM_PROGRAM", "iTerm.app")],
                true
            ),
            Some(Blocks)
        );
        assert_eq!(
            detect_env(&[("GOVRUN_MASCOT", "off"), ("KITTY_WINDOW_ID", "1")], true),
            None
        );
        // GOVRUN_MASCOT=image picks the protocol the terminal supports.
        assert_eq!(
            detect_env(&[img, ("KITTY_WINDOW_ID", "1")], true),
            Some(Kitty)
        );
        assert_eq!(
            detect_env(&[img, ("TERM_PROGRAM", "ghostty")], true),
            Some(Kitty)
        );
        assert_eq!(
            detect_env(&[img, ("TERM_PROGRAM", "WezTerm")], true),
            Some(Kitty)
        );
        assert_eq!(
            detect_env(&[img, ("TERM", "xterm-kitty")], true),
            Some(Kitty)
        );
        assert_eq!(
            detect_env(&[img, ("TERM_PROGRAM", "iTerm.app")], true),
            Some(Iterm2)
        );
        assert_eq!(
            detect_env(&[img, ("LC_TERMINAL", "iTerm2")], true),
            Some(Iterm2)
        );
        assert_eq!(
            detect_env(&[img, ("TERM_PROGRAM", "Apple_Terminal")], true),
            Some(Blocks)
        );
        assert_eq!(
            detect_env(
                &[("KITTY_WINDOW_ID", "1"), ("GOVRUN_MASCOT", "blocks")],
                true
            ),
            Some(Blocks)
        );
        assert_eq!(detect_env(&[("GOVRUN_MASCOT", "off")], true), None);
        assert_eq!(detect_env(&[("GOVRUN_MASCOT", "off")], false), None);
        // Never an image off a terminal or under NO_COLOR.
        assert_eq!(
            detect_env(&[img, ("KITTY_WINDOW_ID", "1")], false),
            Some(Blocks)
        );
        assert_eq!(
            detect_env(
                &[img, ("TERM_PROGRAM", "iTerm.app"), ("NO_COLOR", "1")],
                true
            ),
            Some(Blocks)
        );
        assert_eq!(Kitty.label(), "image (kitty)");
        assert_eq!(Iterm2.label(), "image (iterm2)");
        assert_eq!(Blocks.label(), "blocks (default)");
    }

    #[test]
    fn kitty_encoder_chunks_and_keys() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let seq = kitty_sequence(&data);
        let parts: Vec<&str> = seq.split("\x1b\\").filter(|p| !p.is_empty()).collect();
        let b64_len = STANDARD.encode(&data).len();
        assert_eq!(parts.len(), b64_len.div_ceil(KITTY_CHUNK));
        let (head, first) = parts[0].split_once(';').unwrap_or_default();
        for key in ["a=T", "f=100", "c=14", "r=5", "i=7471", "p=1", "q=2", "m=1"] {
            assert!(head.split(',').any(|k| k.ends_with(key)), "missing {key}");
        }
        assert_eq!(first.len(), KITTY_CHUNK);
        for mid in &parts[1..parts.len() - 1] {
            assert!(mid.starts_with("\x1b_Gm=1;"));
            assert_eq!(mid.len(), "\x1b_Gm=1;".len() + KITTY_CHUNK);
        }
        assert!(parts[parts.len() - 1].starts_with("\x1b_Gm=0;"));
        // Joined payload decodes back to the input.
        let payload: String = parts
            .iter()
            .map(|p| p.split_once(';').map(|x| x.1).unwrap_or_default())
            .collect();
        assert_eq!(STANDARD.decode(payload).unwrap_or_default(), data);
        // Every draw uses the same image and placement ids, so a redraw replaces it.
        assert!(
            kitty_sequence(GUARDIAN_PNG)
                .starts_with("\x1b_Ga=T,f=100,i=7471,p=1,c=14,r=5,C=1,q=2,m=")
        );
        assert!(kitty_delete().contains("i=7471"));
    }

    #[test]
    fn iterm2_encoder_is_one_osc() {
        let seq = iterm2_sequence(GUARDIAN_PNG);
        assert!(seq.starts_with("\x1b]1337;File=inline=1;"));
        assert!(seq.ends_with('\x07'));
        assert_eq!(seq.matches('\x07').count(), 1);
        let (head, b64) = seq
            .trim_end_matches('\x07')
            .split_once(':')
            .unwrap_or_default();
        let size = format!("size={}", GUARDIAN_PNG.len());
        for key in [
            size.as_str(),
            "width=14",
            "height=5",
            "preserveAspectRatio=1",
        ] {
            assert!(head.contains(key), "missing {key}");
        }
        assert_eq!(STANDARD.decode(b64).unwrap_or_default(), GUARDIAN_PNG);
    }

    fn decode(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(png_bytes);
        let mut reader = decoder.read_info().expect("png header");
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).expect("png frame");
        assert_eq!(info.color_type, png::ColorType::Rgba);
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    #[test]
    fn embedded_png_is_168_tall_rgba_with_transparent_background() {
        let (w, h, px) = decode(GUARDIAN_PNG);
        assert_eq!((w as usize, h as usize), (IMAGE_WIDTH, IMAGE_HEIGHT));
        assert_eq!(px.len(), IMAGE_WIDTH * IMAGE_HEIGHT * 4);
        let alpha = |x: usize, y: usize| px[(y * IMAGE_WIDTH + x) * 4 + 3];
        for (x, y) in [(0, 0), (IMAGE_WIDTH - 1, 0), (0, IMAGE_HEIGHT - 1)] {
            assert_eq!(alpha(x, y), 0);
        }
        assert_eq!(alpha(IMAGE_WIDTH / 2, IMAGE_HEIGHT / 2), 255);
        assert!(GUARDIAN_PNG.len() < 48 * 1024);
    }

    #[test]
    fn the_ask_icon_matches_the_turn_icon_in_size_and_differs_in_colour() {
        let (w, h, ask) = decode(GUARDIAN_ASK_PNG);
        assert_eq!((w as usize, h as usize), (IMAGE_WIDTH, IMAGE_HEIGHT));
        let (_, _, turn) = decode(GUARDIAN_PNG);
        assert_ne!(ask, turn);
        // The visor's centre-left: amber on the ask, teal on the turn.
        let at = |px: &[u8]| {
            let i = (99 * IMAGE_WIDTH + 58) * 4;
            (px[i], px[i + 1], px[i + 2])
        };
        let (r, g, b) = at(&ask);
        assert!(r > 200 && g > 120 && b < 60, "{:?}", at(&ask));
        let (r, g, b) = at(&turn);
        assert!(r < 90 && g > 180 && b > 160, "{:?}", at(&turn));
        assert!(GUARDIAN_ASK_PNG.len() < 48 * 1024);
    }

    #[test]
    fn embedded_icns_is_an_icon_file_under_150_kb() {
        assert_eq!(&GUARDIAN_ICNS[..4], b"icns");
        let len = u32::from_be_bytes([
            GUARDIAN_ICNS[4],
            GUARDIAN_ICNS[5],
            GUARDIAN_ICNS[6],
            GUARDIAN_ICNS[7],
        ]);
        assert_eq!(len as usize, GUARDIAN_ICNS.len());
        assert!(GUARDIAN_ICNS.len() < 150 * 1024);
    }

    #[test]
    fn nothing_is_written_off_a_terminal() {
        assert_eq!(image_prefix(Renderer::Kitty, false), "");
        assert_eq!(image_prefix(Renderer::Iterm2, false), "");
        assert_eq!(image_prefix(Renderer::Blocks, true), "");
        let p = image_prefix(Renderer::Kitty, true);
        assert!(p.starts_with("\n\n\n\n\n\x1b[5A\r\x1b7\x1b_G") && p.ends_with("\x1b8"));
    }
}
