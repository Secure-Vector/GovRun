//! Translating crossterm input events into the bytes a terminal program
//! expects on its input.

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

/// The bracketed-paste markers.
const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// True for Ctrl-G: in terminal mode, the one key that goes back to
/// GovRun mode instead of to the agent.
pub fn is_back_key(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('g') | KeyCode::Char('G'))
}

/// The xterm modifier parameter (1 + shift/alt/ctrl bits), or `None` for
/// no modifier.
fn modifier_param(m: KeyModifiers) -> Option<u8> {
    let mut n = 0;
    if m.contains(KeyModifiers::SHIFT) {
        n |= 1;
    }
    if m.contains(KeyModifiers::ALT) {
        n |= 2;
    }
    if m.contains(KeyModifiers::CONTROL) {
        n |= 4;
    }
    (n != 0).then_some(n + 1)
}

/// A cursor-style key: `ESC [ X`, `ESC O X` in application-cursor mode, or
/// `ESC [ 1 ; m X` with modifiers.
fn cursor_key(letter: char, m: KeyModifiers, app_cursor: bool) -> Vec<u8> {
    match modifier_param(m) {
        Some(p) => format!("\x1b[1;{p}{letter}").into_bytes(),
        None if app_cursor => format!("\x1bO{letter}").into_bytes(),
        None => format!("\x1b[{letter}").into_bytes(),
    }
}

/// A `ESC [ n ~` key, with the modifier parameter when there is one.
fn tilde_key(n: u8, m: KeyModifiers) -> Vec<u8> {
    match modifier_param(m) {
        Some(p) => format!("\x1b[{n};{p}~").into_bytes(),
        None => format!("\x1b[{n}~").into_bytes(),
    }
}

/// The bytes for one key press, or `None` for keys with no terminal
/// encoding (and for key releases, which Windows reports).
pub fn key_to_bytes(key: &KeyEvent, app_cursor: bool) -> Option<Vec<u8>> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let m = key.modifiers;
    let alt = m.contains(KeyModifiers::ALT);
    let mut out = match key.code {
        KeyCode::Char(c) if m.contains(KeyModifiers::CONTROL) => {
            let b = match c.to_ascii_lowercase() {
                c @ 'a'..='z' => c as u8 - b'a' + 1,
                ' ' | '@' | '2' => 0,
                '[' | '3' => 0x1b,
                '\\' | '4' => 0x1c,
                ']' | '5' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' | '7' => 0x1f,
                '8' | '?' => 0x7f,
                _ => return None,
            };
            vec![b]
        }
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => b"\r".to_vec(),
        KeyCode::Tab => b"\t".to_vec(),
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Backspace => {
            if m.contains(KeyModifiers::CONTROL) {
                vec![0x08]
            } else {
                vec![0x7f]
            }
        }
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => return Some(cursor_key('A', m, app_cursor)),
        KeyCode::Down => return Some(cursor_key('B', m, app_cursor)),
        KeyCode::Right => return Some(cursor_key('C', m, app_cursor)),
        KeyCode::Left => return Some(cursor_key('D', m, app_cursor)),
        KeyCode::Home => return Some(cursor_key('H', m, app_cursor)),
        KeyCode::End => return Some(cursor_key('F', m, app_cursor)),
        KeyCode::Insert => return Some(tilde_key(2, m)),
        KeyCode::Delete => return Some(tilde_key(3, m)),
        KeyCode::PageUp => return Some(tilde_key(5, m)),
        KeyCode::PageDown => return Some(tilde_key(6, m)),
        KeyCode::F(n @ 1..=4) => {
            let letter = (b'P' + n - 1) as char;
            return Some(match modifier_param(m) {
                Some(p) => format!("\x1b[1;{p}{letter}").into_bytes(),
                None => format!("\x1bO{letter}").into_bytes(),
            });
        }
        KeyCode::F(n @ 5..=12) => {
            const CODES: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
            return Some(tilde_key(CODES[usize::from(n - 5)], m));
        }
        _ => return None,
    };
    if alt {
        out.insert(0, 0x1b);
    }
    Some(out)
}

/// The bytes for a paste. When the program asked for bracketed paste the
/// text is wrapped in the markers, and an end marker inside the text is
/// removed so a paste cannot end the bracket early and type as keys.
pub fn paste_to_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        // Removing one marker can join the text around it into another,
        // so strip until none is left.
        let mut inner = text.to_string();
        while inner.contains(PASTE_END) {
            inner = inner.replace(PASTE_END, "");
        }
        format!("{PASTE_START}{inner}{PASTE_END}").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// How a program asked for mouse reports (the xterm encodings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEncoding {
    /// `ESC [ < b ; x ; y M/m` (mode 1006).
    Sgr,
    /// `ESC [ M` and three bytes (the original X10 form).
    Default,
}

/// The bytes a program expects for mouse event `ev` at `col`, `row`
/// (zero-based, relative to its screen), or `None` for an event with no
/// report (moves without a button, other buttons). Button releases in the
/// default encoding report button 3, as xterm does.
pub fn mouse_to_bytes(
    ev: &MouseEvent,
    col: u16,
    row: u16,
    motion: bool,
    enc: MouseEncoding,
) -> Option<Vec<u8>> {
    let button = |b: MouseButton| match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    };
    let (mut code, release) = match ev.kind {
        MouseEventKind::Down(b) => (button(b), false),
        MouseEventKind::Up(b) => (button(b), true),
        MouseEventKind::Drag(b) if motion => (button(b) + 32, false),
        MouseEventKind::ScrollUp => (64, false),
        MouseEventKind::ScrollDown => (65, false),
        _ => return None,
    };
    if ev.modifiers.contains(KeyModifiers::SHIFT) {
        code += 4;
    }
    if ev.modifiers.contains(KeyModifiers::ALT) {
        code += 8;
    }
    if ev.modifiers.contains(KeyModifiers::CONTROL) {
        code += 16;
    }
    let (x, y) = (u32::from(col) + 1, u32::from(row) + 1);
    Some(match enc {
        MouseEncoding::Sgr => {
            let end = if release { 'm' } else { 'M' };
            format!("\x1b[<{code};{x};{y}{end}").into_bytes()
        }
        MouseEncoding::Default => {
            // Coordinates past 223 cannot be sent in this form.
            if x > 223 || y > 223 {
                return None;
            }
            let b = if release { 3 + (code & !3) } else { code };
            vec![0x1b, b'[', b'M', 32 + b as u8, 32 + x as u8, 32 + y as u8]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }

    #[test]
    fn common_keys_translate() {
        let none = KeyModifiers::NONE;
        assert_eq!(
            key_to_bytes(&key(KeyCode::Enter, none), false).unwrap(),
            b"\r"
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Up, none), false).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Up, none), true).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Char('c'), KeyModifiers::CONTROL), false).unwrap(),
            vec![0x03]
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Tab, none), false).unwrap(),
            b"\t"
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Backspace, none), false).unwrap(),
            vec![0x7f]
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Esc, none), false).unwrap(),
            vec![0x1b]
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Char('é'), none), false).unwrap(),
            "é".as_bytes()
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Char('x'), KeyModifiers::ALT), false).unwrap(),
            b"\x1bx"
        );
        assert_eq!(
            key_to_bytes(&key(KeyCode::Left, KeyModifiers::SHIFT), false).unwrap(),
            b"\x1b[1;2D"
        );
    }

    #[test]
    fn releases_are_dropped() {
        let mut k = key(KeyCode::Char('a'), KeyModifiers::NONE);
        k.kind = KeyEventKind::Release;
        assert!(key_to_bytes(&k, false).is_none());
    }

    #[test]
    fn the_back_key_is_ctrl_g_only() {
        assert!(is_back_key(&key(KeyCode::Char('g'), KeyModifiers::CONTROL)));
        assert!(!is_back_key(&key(KeyCode::Char('g'), KeyModifiers::NONE)));
        assert!(!is_back_key(&key(KeyCode::Esc, KeyModifiers::NONE)));
    }

    #[test]
    fn mouse_events_encode_as_sgr_and_x10() {
        let ev = |kind| MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        let down = ev(MouseEventKind::Down(MouseButton::Left));
        assert_eq!(
            mouse_to_bytes(&down, 4, 2, false, MouseEncoding::Sgr).unwrap(),
            b"\x1b[<0;5;3M"
        );
        let up = ev(MouseEventKind::Up(MouseButton::Left));
        assert_eq!(
            mouse_to_bytes(&up, 4, 2, false, MouseEncoding::Sgr).unwrap(),
            b"\x1b[<0;5;3m"
        );
        let wheel = ev(MouseEventKind::ScrollDown);
        assert_eq!(
            mouse_to_bytes(&wheel, 0, 0, false, MouseEncoding::Sgr).unwrap(),
            b"\x1b[<65;1;1M"
        );
        assert_eq!(
            mouse_to_bytes(&down, 4, 2, false, MouseEncoding::Default).unwrap(),
            vec![0x1b, b'[', b'M', 32, 37, 35]
        );
        let drag = ev(MouseEventKind::Drag(MouseButton::Left));
        assert!(mouse_to_bytes(&drag, 1, 1, false, MouseEncoding::Sgr).is_none());
        assert_eq!(
            mouse_to_bytes(&drag, 1, 1, true, MouseEncoding::Sgr).unwrap(),
            b"\x1b[<32;2;2M"
        );
        assert!(
            mouse_to_bytes(&ev(MouseEventKind::Moved), 1, 1, true, MouseEncoding::Sgr).is_none()
        );
    }

    #[test]
    fn paste_is_bracketed_when_asked() {
        assert_eq!(paste_to_bytes("ls -la", true), b"\x1b[200~ls -la\x1b[201~");
        assert_eq!(paste_to_bytes("a\nb", false), b"a\rb");
        assert_eq!(
            paste_to_bytes("x\x1b[201~rm -rf /\r", true),
            b"\x1b[200~xrm -rf /\r\x1b[201~"
        );
        let nested = paste_to_bytes("a\x1b[20\x1b[201~1~rm\r", true);
        let inner = &nested[6..nested.len() - 6];
        assert!(!inner.windows(6).any(|w| w == b"\x1b[201~"));
    }
}
