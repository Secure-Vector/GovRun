//! One comparison for every protected name, protected path and secret
//! name the floor matches: names the way case-insensitive,
//! normalisation-insensitive file systems compare them.
//!
//! APFS and HFS+ (macOS) compare names after canonical decomposition
//! (NFD) and Unicode case folding, so `.ſſh` (U+017F, long s) is `.ssh`
//! and `hooKs` with the Kelvin sign (U+212A) is `hooks`; HFS+ also skips
//! a few invisible marks (zero-width joiners, bidi controls). NTFS
//! (Windows) folds case with its own upper-case table, which maps `ſ` to
//! `S`. [`fold_name`] folds the union, so a name either file system
//! treats as a protected one folds to the protected spelling.
//!
//! The fold applies on Linux too, although there `.ſſh` is a different
//! folder from `.ssh`: a match there is only an extra Ask (a false
//! positive), never a missed one, and the code stays the same on every
//! platform. Comparisons that *allow* something (inside the workspace)
//! do not use it on Linux; see `same_component`.

use crate::fold_table::LATIN_NFD;

/// Characters HFS+ ignores in names: zero-width (non-)joiners and marks,
/// bidi embeddings and overrides, the deprecated format characters, and
/// the byte order mark. Dropped before comparing.
fn ignorable(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Simple case folding where it differs from lower-casing one character,
/// and the canonical singletons that decompose to ASCII. Checked before
/// the decomposition so `İ` (U+0130) folds to `i`, not `i` plus a dot.
fn special(c: char) -> Option<char> {
    Some(match c {
        '\u{17f}' => 's',             // ſ LATIN SMALL LETTER LONG S
        '\u{212a}' => 'k',            // KELVIN SIGN
        '\u{130}' | '\u{131}' => 'i', // İ and dotless ı: both to i
        '\u{37e}' => ';',             // GREEK QUESTION MARK (NFD is ';')
        '\u{1fef}' => '`',            // GREEK VARIA (NFD is '`')
        '\u{3c2}' => '\u{3c3}',       // final sigma folds to sigma
        '\u{1e9e}' => '\u{df}',       // capital sharp s folds to ß (ß stays)
        _ => return None,
    })
}

/// One character lower-cased the simple way: its lower case when that is
/// a single character, else the character itself.
fn lower(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// `s` decomposed (NFD for the Latin letters, U+00C0 to U+024F, and the
/// ASCII singletons; other scripts compare as written), case-folded, and
/// without the characters HFS+ ignores. Two names that fold alike are
/// one name on macOS (and, for case, on Windows).
pub fn fold_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else if ignorable(c) {
        } else if let Some(f) = special(c) {
            out.push(f);
        } else if let Ok(i) = LATIN_NFD.binary_search_by(|(k, _)| k.cmp(&c)) {
            out.extend(LATIN_NFD[i].1.chars().map(lower));
        } else {
            out.push(lower(c));
        }
    }
    out
}

/// `a` and `b` name the same file or folder on a folding file system.
pub fn names_match(a: &str, b: &str) -> bool {
    a == b || fold_name(a) == fold_name(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_as_apfs_and_ntfs_compare() {
        assert_eq!(fold_name(".\u{17f}\u{17f}h"), ".ssh");
        assert_eq!(fold_name("hoo\u{212a}s"), "hooks");
        assert_eq!(fold_name("HOOKS"), "hooks");
        assert_eq!(fold_name("\u{130}\u{131}"), "ii");
        assert_eq!(fold_name("gov\u{200d}run"), "govrun");
        assert_eq!(fold_name("stra\u{df}e"), "stra\u{df}e");
        assert_eq!(fold_name("STRA\u{1e9e}E"), "stra\u{df}e");
        // Composed and decomposed spellings are one name.
        assert_eq!(fold_name("caf\u{e9}"), fold_name("cafe\u{301}"));
        assert_eq!(fold_name("CAF\u{c9}"), fold_name("cafe\u{301}"));
        // A composed letter is not its base letter.
        assert_ne!(fold_name("\u{e9}"), "e");
        // Fullwidth letters are other characters on APFS: not folded.
        assert_ne!(fold_name(".\u{ff47}ovrun"), ".govrun");
        assert!(names_match(".GIT", ".git"));
    }

    #[test]
    fn the_table_is_sorted() {
        assert!(LATIN_NFD.windows(2).all(|w| w[0].0 < w[1].0));
    }
}
