//! The one escaper for external text a person reads before answering:
//! characters that change how text renders without showing themselves
//! are written out as `[U+XXXX]`. Used by the phone summary (remote
//! approval), the local ask card, `/permissions` and the receipt, so all
//! of them show the same thing.

/// True for a character that changes how text around it renders without
/// showing itself: Unicode format characters (General_Category Cf, the
/// bidi overrides and isolates, zero-width marks, the soft hyphen), the
/// line and paragraph separators, and control characters; plus letters
/// and marks that render as blank space (the combining grapheme joiner,
/// the Hangul fillers, the Khmer invisible vowels, the Braille blank, the
/// variation selectors), so
/// `rm\u{3164}-rf` cannot read as `rm -rf` on a phone.
pub fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c as u32,
            0x00AD
            | 0x034F
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0x2800
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
            | 0xE0100..=0xE01EF)
}

/// `text` with every [`hidden`] character shown as `[U+XXXX]`, so the
/// phone renders what the command is, never a reordered or hidden part
/// of it. A tab or line break reads as a space. The one exception is a
/// single text or emoji presentation selector right after an emoji (see
/// [`emoji_selector`]), so `❤️` reads as a heart, not `❤[U+FE0F]`.
pub fn visible(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        match c {
            '\t' | '\n' | '\r' => out.push(' '),
            c if hidden(c) && !emoji_selector(prev, c, chars.get(i + 1).copied()) => {
                out.push_str(&format!("[U+{:04X}]", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

/// True when `c` is U+FE0E or U+FE0F directly after a symbol with the
/// Unicode Emoji property ([`emoji`]), and not followed by another
/// variation selector. Every other selector, a run of two or more, one
/// after ASCII and U+E0100..U+E01EF stay escaped.
fn emoji_selector(prev: Option<char>, c: char, next: Option<char>) -> bool {
    let selector = |c: char| matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF);
    matches!(c, '\u{FE0E}' | '\u{FE0F}')
        && prev.is_some_and(|p| !hidden(p) && emoji(p))
        && !next.is_some_and(selector)
}

/// The non-ASCII code points with the Unicode Emoji property below the
/// emoji planes, plus U+1F000..U+1FAFF.
fn emoji(c: char) -> bool {
    matches!(c as u32,
        0x00A9 | 0x00AE | 0x203C | 0x2049 | 0x2122 | 0x2139
        | 0x2194..=0x2199 | 0x21A9..=0x21AA | 0x231A..=0x231B | 0x2328 | 0x23CF
        | 0x23E9..=0x23F3 | 0x23F8..=0x23FA | 0x24C2 | 0x25AA..=0x25AB | 0x25B6
        | 0x25C0 | 0x25FB..=0x25FE | 0x2600..=0x2604 | 0x260E | 0x2611
        | 0x2614..=0x2615 | 0x2618 | 0x261D | 0x2620 | 0x2622..=0x2623 | 0x2626
        | 0x262A | 0x262E..=0x262F | 0x2638..=0x263A | 0x2640 | 0x2642
        | 0x2648..=0x2653 | 0x265F..=0x2660 | 0x2663 | 0x2665..=0x2666 | 0x2668
        | 0x267B | 0x267E..=0x267F | 0x2692..=0x2697 | 0x2699 | 0x269B..=0x269C
        | 0x26A0..=0x26A1 | 0x26A7 | 0x26AA..=0x26AB | 0x26B0..=0x26B1
        | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26C8 | 0x26CE..=0x26CF | 0x26D1
        | 0x26D3..=0x26D4 | 0x26E9..=0x26EA | 0x26F0..=0x26F5 | 0x26F7..=0x26FA
        | 0x26FD | 0x2702 | 0x2705 | 0x2708..=0x270D | 0x270F | 0x2712 | 0x2714
        | 0x2716 | 0x271D | 0x2721 | 0x2728 | 0x2733..=0x2734 | 0x2744 | 0x2747
        | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757 | 0x2763..=0x2764
        | 0x2795..=0x2797 | 0x27A1 | 0x27B0 | 0x27BF | 0x2934..=0x2935
        | 0x2B05..=0x2B07 | 0x2B1B..=0x2B1C | 0x2B50 | 0x2B55 | 0x3030 | 0x303D
        | 0x3297 | 0x3299 | 0x1F000..=0x1FAFF)
}
