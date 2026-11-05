//! Working notes: the model's own durable memory of the task (the write
//! strategy). Notes are short lines, kept verbatim across compaction, drops
//! and the hard guard; they render as one pinned block after the summary
//! and before the recent turns.

use super::{EntryId, EntryKind, Layer, Ledger};

/// Notes kept at most; older ones fold into one `earlier` note.
pub const NOTES_MAX: usize = 40;
/// Characters of one note, at most.
pub const NOTE_CHARS: usize = 300;
/// Key of the note that holds folded older notes; reserved.
pub const FOLDED_KEY: &str = "earlier";
/// Characters of a note key, at most.
pub const NOTE_KEY_CHARS: usize = 40;

/// Why a key was refused, as the tool reports it.
pub const KEY_RULE: &str = "key: letters, digits, `-` and `_` only, up to 40, not `earlier`";

/// A key the model may use: letters, digits, `-` and `_`, 1 to 40 of
/// them, and not the reserved [`FOLDED_KEY`].
pub fn valid_key(key: &str) -> Result<&str, String> {
    let k = key.trim();
    let ok = !k.is_empty()
        && k.chars().count() <= NOTE_KEY_CHARS
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && k != FOLDED_KEY;
    if ok { Ok(k) } else { Err(KEY_RULE.to_string()) }
}

/// One note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub key: Option<String>,
    pub text: String,
}

/// The session's notes, in the order they were written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoteBook {
    notes: Vec<Note>,
}

fn bounded(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > NOTE_CHARS {
        let mut t: String = flat.chars().take(NOTE_CHARS - 1).collect();
        t.push('…');
        t
    } else {
        flat
    }
}

impl NoteBook {
    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    pub fn len(&self) -> usize {
        self.notes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }

    /// Writes a note; a keyed note replaces the one with the same key (see
    /// [`valid_key`]). Text is flattened to one line of at most
    /// [`NOTE_CHARS`]. Past [`NOTES_MAX`] the oldest notes fold into one
    /// `earlier` note; returns how many were folded.
    pub fn write(&mut self, key: Option<&str>, text: &str) -> Result<usize, String> {
        let key = match key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => Some(valid_key(k)?.to_string()),
            None => None,
        };
        let note = Note {
            key: key.clone(),
            text: bounded(text),
        };
        match key
            .as_ref()
            .and_then(|k| self.notes.iter().position(|n| n.key.as_ref() == Some(k)))
        {
            Some(i) => self.notes[i] = note,
            None => self.notes.push(note),
        }
        Ok(self.fold())
    }

    /// Removes the note with `key`; true when there was one.
    pub fn clear(&mut self, key: &str) -> bool {
        let before = self.notes.len();
        self.notes.retain(|n| n.key.as_deref() != Some(key));
        self.notes.len() != before
    }

    fn fold(&mut self) -> usize {
        if self.notes.len() <= NOTES_MAX {
            return 0;
        }
        // Everything but the newest NOTES_MAX - 1 notes becomes one line.
        let cut = self.notes.len() - (NOTES_MAX - 1);
        let old: Vec<Note> = self.notes.drain(..cut).collect();
        let joined = old
            .iter()
            .map(|n| match &n.key {
                Some(k) if k != FOLDED_KEY => format!("{k}: {}", n.text),
                _ => n.text.clone(),
            })
            .collect::<Vec<_>>()
            .join("; ");
        self.notes.insert(
            0,
            Note {
                key: Some(FOLDED_KEY.to_string()),
                text: bounded(&joined),
            },
        );
        cut
    }

    /// The block the model sees.
    pub fn render(&self) -> String {
        let mut out = String::from("Your notes (kept verbatim across compaction):\n");
        for n in &self.notes {
            match &n.key {
                Some(k) => out.push_str(&format!("- [{k}] {}\n", n.text)),
                None => out.push_str(&format!("- {}\n", n.text)),
            }
        }
        out
    }

    /// The `.govrun/notes/<session>.md` file.
    pub fn to_markdown(&self) -> String {
        let mut out = String::from("# Notes\n\n");
        for n in &self.notes {
            match &n.key {
                Some(k) => out.push_str(&format!("- [{k}] {}\n", n.text)),
                None => out.push_str(&format!("- {}\n", n.text)),
            }
        }
        out
    }

    /// Reads a notes file written by [`NoteBook::to_markdown`].
    pub fn from_markdown(text: &str) -> NoteBook {
        let mut book = NoteBook::default();
        for line in text.lines() {
            let Some(item) = line.trim().strip_prefix("- ") else {
                continue;
            };
            let (key, body) = match item.strip_prefix('[').and_then(|r| r.split_once("] ")) {
                Some((k, b)) if k == FOLDED_KEY || valid_key(k).is_ok() => (Some(k), b),
                _ => (None, item),
            };
            book.notes.push(Note {
                key: key.map(str::to_string),
                text: bounded(body),
            });
        }
        book.fold();
        book
    }
}

impl Ledger {
    /// Puts the notes into the context as one pinned block after the
    /// summary (replacing the previous block; removed when empty).
    pub fn set_notes(&mut self, book: &NoteBook) {
        let existing: Option<EntryId> = self
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::Notes)
            .map(|e| e.id);
        self.notes = book.len();
        match (existing, book.is_empty()) {
            (Some(id), true) => self.entries.retain(|e| e.id != id),
            (Some(id), false) => {
                self.replace_text(id, book.render());
            }
            (None, true) => {}
            (None, false) => {
                let id = self.push(
                    Layer::RollingSummary,
                    EntryKind::Notes,
                    book.render(),
                    Some("notes".to_string()),
                );
                self.pin(id);
            }
        }
    }

    /// Notes in the context.
    pub fn notes_count(&self) -> usize {
        self.notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyed_notes_replace_and_clear_and_text_is_bounded() {
        let mut b = NoteBook::default();
        b.write(Some("plan"), "read lib.rs\nthen   edit").unwrap();
        b.write(None, &"x".repeat(500)).unwrap();
        b.write(Some("plan"), "edit lib.rs").unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(b.notes()[0].text, "edit lib.rs");
        assert_eq!(b.notes()[1].text.chars().count(), NOTE_CHARS);
        assert!(b.clear("plan"));
        assert!(!b.clear("plan"));
        assert_eq!(b.len(), 1);
    }

    #[test]
    fn past_forty_the_oldest_fold_into_one_note() {
        let mut b = NoteBook::default();
        let mut folded = 0;
        for i in 0..45 {
            folded += b
                .write(Some(&format!("k{i}")), &format!("note {i}"))
                .unwrap();
        }
        assert_eq!(folded, 10);
        assert_eq!(b.len(), NOTES_MAX);
        assert_eq!(b.notes()[0].key.as_deref(), Some(FOLDED_KEY));
        assert!(b.notes()[0].text.starts_with("k0: note 0; k1: note 1"));
        assert_eq!(b.notes()[NOTES_MAX - 1].text, "note 44");
        let back = NoteBook::from_markdown(&b.to_markdown());
        assert_eq!(back, b);
    }

    #[test]
    fn keys_are_bounded_plain_and_never_the_folded_one() {
        let mut b = NoteBook::default();
        assert_eq!(
            b.write(Some(&"k".repeat(50_000)), "x"),
            Err(KEY_RULE.into())
        );
        assert_eq!(b.write(Some("a]\n- [x"), "x"), Err(KEY_RULE.into()));
        assert_eq!(b.write(Some(FOLDED_KEY), "x"), Err(KEY_RULE.into()));
        assert!(b.is_empty());
        b.write(Some("ok_key-1"), "fine").unwrap();
        assert_eq!(NoteBook::from_markdown(&b.to_markdown()), b);
        // A hand-edited file with a bad key keeps the line, unkeyed.
        let odd = NoteBook::from_markdown("- [bad key] text\n");
        assert_eq!(odd.notes()[0].key, None);
        assert_eq!(odd.notes()[0].text, "[bad key] text");
    }
}
