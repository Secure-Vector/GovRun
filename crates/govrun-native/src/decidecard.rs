//! The `/decide` card: one question to the decision model, written row by
//! row instead of on one line. `/decide` typed alone opens it. Rows: the
//! decision model (Enter on it opens the decision list), the
//! question, its kind (choice, yes/no, score), the options or levels (none
//! for yes/no) and what the model looks at (your recent lines, the diff,
//! the last tool output, or a file typed on the row). Enter asks it
//! through the same path as `/decide <question> | <form>`; Esc closes.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use govrun_govern::decided::Form;

use crate::delegcard::DelegLine;
use crate::slash::{DecideArg, DecideState};

/// The kinds, in the order ←/→ cycles them.
/// Two examples under the card's help line and after a `/decide` that
/// cannot be read.
pub const DECIDE_EXAMPLES: [&str; 2] = [
    "which module owns retries? | auth, billing, api",
    "is this safe to run now? | yes/no",
];

pub const KINDS: [&str; 3] = ["choice", "yes/no", "score"];
/// What the model looks at, in the order ←/→ cycles them.
pub const LOOKS: [&str; 4] = [
    "my recent lines",
    "the diff",
    "the last tool output",
    "a file",
];

pub const MODEL_ROW: usize = 0;
pub const QUESTION_ROW: usize = 1;
const KIND_ROW: usize = 2;
const LIST_ROW: usize = 3;
const LOOK_ROW: usize = 4;
const ROWS: usize = 5;
/// The longest text typed on a row, in characters.
const TEXT_MAX: usize = 400;

/// The card's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecideCard {
    /// The decision model's catalog id; empty when none is picked.
    pub model: String,
    pub question: String,
    /// An index into [`KINDS`].
    pub kind: usize,
    /// The choice's options, a comma list.
    pub options: String,
    /// The score's levels, lowest first, a comma list.
    pub levels: String,
    /// An index into [`LOOKS`].
    pub look: usize,
    /// The file's path when [`LOOKS`] is `a file`.
    pub path: String,
    pub cursor: usize,
    /// Why Enter did not ask yet.
    pub error: Option<String>,
    /// Why the model cannot be asked now (unavailable, or waiting for
    /// `/decide confirm`): row 1 shows it instead of `Enter changes`.
    pub blocked: Option<String>,
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecideKey {
    Stay,
    Close,
    Ask(DecideArg),
    /// Enter on the `decision model` row, or with none picked: the
    /// decision list.
    PickModel,
}

impl DecideCard {
    /// The card for decision model `model` (empty: none picked yet, the
    /// cursor on the `decision model` row).
    pub fn new(model: &str) -> DecideCard {
        DecideCard {
            model: model.to_string(),
            question: String::new(),
            kind: 0,
            options: String::new(),
            levels: String::new(),
            look: 0,
            path: String::new(),
            cursor: if model.is_empty() {
                MODEL_ROW
            } else {
                QUESTION_ROW
            },
            error: None,
            blocked: None,
        }
    }

    fn yes_no(&self) -> bool {
        KINDS[self.kind] == "yes/no"
    }

    fn file(&self) -> bool {
        LOOKS[self.look] == "a file"
    }

    /// The text the cursor's row types into, if it takes typing.
    fn typed(&mut self) -> Option<&mut String> {
        match self.cursor {
            QUESTION_ROW => Some(&mut self.question),
            LIST_ROW if KINDS[self.kind] == "score" => Some(&mut self.levels),
            LIST_ROW => Some(&mut self.options),
            LOOK_ROW if self.file() => Some(&mut self.path),
            _ => None,
        }
    }

    fn step(&mut self, down: bool) {
        let mut next = self.cursor;
        loop {
            next = if down {
                (next + 1) % ROWS
            } else {
                (next + ROWS - 1) % ROWS
            };
            if next != LIST_ROW || !self.yes_no() {
                break;
            }
        }
        self.cursor = next;
    }

    fn cycle(&mut self, right: bool) {
        let (at, n) = match self.cursor {
            KIND_ROW => (&mut self.kind, KINDS.len()),
            LOOK_ROW => (&mut self.look, LOOKS.len()),
            _ => return,
        };
        *at = if right {
            (*at + 1) % n
        } else {
            (*at + n - 1) % n
        };
    }

    /// The question as `/decide` takes it, or why not yet.
    pub fn arg(&self) -> Result<DecideArg, String> {
        let question = self.question.trim();
        if question.is_empty() {
            return Err("type the question".to_string());
        }
        let words = |t: &str| -> Vec<String> {
            t.split(',')
                .map(|w| w.trim().to_string())
                .filter(|w| !w.is_empty())
                .collect()
        };
        let form = match KINDS[self.kind] {
            "yes/no" => Form::YesNo,
            "score" => Form::Score(words(&self.levels.replace("..", ","))),
            _ => Form::Choice(words(&self.options)),
        };
        form.check()?;
        let state = match LOOKS[self.look] {
            "the diff" => DecideState::Diff,
            "the last tool output" => DecideState::Last,
            "a file" if self.path.trim().is_empty() => {
                return Err("type the file's path".to_string());
            }
            "a file" => DecideState::File(self.path.trim().to_string()),
            _ => DecideState::Transcript,
        };
        Ok(DecideArg {
            question: question.to_string(),
            form,
            state,
        })
    }

    /// Pasted text goes into the row being typed.
    pub fn paste(&mut self, text: &str) {
        let one: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if let Some(t) = self.typed() {
            let room = TEXT_MAX.saturating_sub(t.chars().count());
            t.extend(one.chars().take(room));
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> DecideKey {
        let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        match k.code {
            KeyCode::Esc => DecideKey::Close,
            KeyCode::Enter if self.cursor == MODEL_ROW || self.model.is_empty() => {
                DecideKey::PickModel
            }
            KeyCode::Enter => match self.arg() {
                Ok(a) => DecideKey::Ask(a),
                Err(e) => {
                    self.error = Some(e);
                    DecideKey::Stay
                }
            },
            KeyCode::Down | KeyCode::Tab => {
                self.step(true);
                DecideKey::Stay
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.step(false);
                DecideKey::Stay
            }
            KeyCode::Left => {
                self.cycle(false);
                DecideKey::Stay
            }
            KeyCode::Right => {
                self.cycle(true);
                DecideKey::Stay
            }
            KeyCode::Backspace => {
                if let Some(t) = self.typed() {
                    t.pop();
                }
                DecideKey::Stay
            }
            KeyCode::Char(c) if plain && !c.is_control() => {
                if let Some(t) = self.typed()
                    && t.chars().count() < TEXT_MAX
                {
                    t.push(c);
                }
                DecideKey::Stay
            }
            _ => DecideKey::Stay,
        }
    }

    /// The card's lines, top to bottom (drawn like the delegation card).
    pub fn lines(&self) -> Vec<DelegLine> {
        self.lines_at(usize::MAX)
    }

    /// [`DecideCard::lines`] for a screen `width` columns wide: both
    /// example lines when it is wide, the first alone when it is narrow.
    pub fn lines_at(&self, width: usize) -> Vec<DelegLine> {
        let value = |label: &str, value: String, row: usize| DelegLine::Value {
            label: label.to_string(),
            value,
            focused: self.cursor == row,
        };
        let or = |t: &str, row: usize, empty: &str| {
            if t.is_empty() && self.cursor != row {
                empty.to_string()
            } else {
                govrun_tui::sanitize(t)
            }
        };
        let title = if self.model.is_empty() {
            "Ask a decision model one question".to_string()
        } else {
            format!(
                "Ask {} one question",
                govrun_core::decision_short(&self.model)
            )
        };
        let model = if self.model.is_empty() {
            "decision model: none · Enter picks one".to_string()
        } else if let Some(b) = &self.blocked {
            format!("{b} · Enter changes")
        } else {
            format!("decision model: {} · Enter changes", self.model)
        };
        let mut v = vec![
            DelegLine::Title(title),
            DelegLine::Muted(crate::slash::DECIDE_LINE.to_string()),
        ];
        let shown = if width < 100 {
            1
        } else {
            DECIDE_EXAMPLES.len()
        };
        for e in &DECIDE_EXAMPLES[..shown] {
            v.push(DelegLine::Muted(format!("e.g. {e}")));
        }
        v.extend([
            DelegLine::Blank,
            DelegLine::Row {
                text: model,
                focused: self.cursor == MODEL_ROW,
            },
            value(
                "question",
                or(&self.question, QUESTION_ROW, "type the question"),
                QUESTION_ROW,
            ),
            value("kind", format!("◂ {} ▸", KINDS[self.kind]), KIND_ROW),
        ]);
        match KINDS[self.kind] {
            "choice" => v.push(value(
                "options",
                or(&self.options, LIST_ROW, "a comma list: auth, billing, api"),
                LIST_ROW,
            )),
            "score" => v.push(value(
                "levels",
                or(&self.levels, LIST_ROW, "lowest first: low, medium, high"),
                LIST_ROW,
            )),
            _ => {}
        }
        let look = if self.file() {
            format!(
                "◂ a file ▸ {}",
                or(&self.path, LOOK_ROW, "type a path inside the start folder")
            )
        } else {
            format!("◂ {} ▸", LOOKS[self.look])
        };
        v.push(value("look at", look, LOOK_ROW));
        v.push(DelegLine::Blank);
        if let Some(e) = &self.error {
            v.push(DelegLine::Warning(e.clone()));
        }
        v.push(DelegLine::Muted(
            "the answer is a decided: line in the transcript, and the model reads it at its next step"
                .to_string(),
        ));
        v
    }

    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        match self.cursor {
            MODEL_ROW => &[
                ("↑/↓", "row"),
                ("Enter", "pick the model"),
                ("Esc", "close"),
            ],
            KIND_ROW => &[
                ("↑/↓", "row"),
                ("←/→", "kind"),
                ("Enter", "ask"),
                ("Esc", "close"),
            ],
            LOOK_ROW if !self.file() => &[
                ("↑/↓", "row"),
                ("←/→", "look at"),
                ("Enter", "ask"),
                ("Esc", "close"),
            ],
            _ => &[
                ("↑/↓", "row"),
                ("type", "text"),
                ("Enter", "ask"),
                ("Esc", "close"),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn typed(c: &mut DecideCard, s: &str) {
        for ch in s.chars() {
            c.on_key(key(KeyCode::Char(ch)));
        }
    }

    #[test]
    fn the_rows_build_the_same_question_as_the_one_line_form() {
        let mut c = DecideCard::new("jev-latest");
        assert!(matches!(c.on_key(key(KeyCode::Enter)), DecideKey::Stay));
        assert_eq!(c.error.as_deref(), Some("type the question"));
        typed(&mut c, "which module?");
        c.on_key(key(KeyCode::Down));
        c.on_key(key(KeyCode::Down));
        typed(&mut c, "auth, billing");
        c.on_key(key(KeyCode::Down));
        c.on_key(key(KeyCode::Right));
        let DecideKey::Ask(a) = c.on_key(key(KeyCode::Enter)) else {
            panic!("{c:?}")
        };
        assert_eq!(
            a,
            crate::slash::parse_decide(Some("which module? | auth, billing @diff")).unwrap()
        );
        // Yes/no hides the list row: down from kind goes to look at.
        let mut y = DecideCard::new("jev-latest");
        y.on_key(key(KeyCode::Down));
        y.on_key(key(KeyCode::Right));
        y.on_key(key(KeyCode::Down));
        assert_eq!(y.cursor, LOOK_ROW);
        assert!(
            !y.lines()
                .iter()
                .any(|l| matches!(l, DelegLine::Value { label, .. } if label == "options"))
        );
    }
}
