//! The delegation card: what the decision model may do with asks. It
//! opens after a decision model is picked and on `/decide delegate`.
//! Enter saves to the user's config (`[decision."<id>"]`), never the
//! repository's policy; Esc keeps what was saved (annotate until the user
//! chooses).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use govrun_govern::decide::{MIN_CONFIDENCE_FLOOR, MIN_CONFIDENCE_TOP, clamp_confidence};
use govrun_govern::{DelegateLevel, Delegation};

/// The fixed exclusions as the card lists them, short (the full words are
/// [`govrun_govern::FIXED_EXCLUSIONS`] and docs/security-model.md).
const CARD_EXCLUSIONS: &str = "git push, rm, writes outside the start folder, network calls, sudo, eval and sh -c, scripts and programs, files written this session, machine and git settings, floor marks";

/// The rows the cursor stands on.
const ROWS: usize = 5;
const CONFIDENCE_ROW: usize = 3;
const EXCLUDE_ROW: usize = 4;
/// The longest exclusion list typed, in characters.
const EXCLUDE_MAX: usize = 400;

/// The card's state.
#[derive(Debug, Clone, PartialEq)]
pub struct DelegationCard {
    /// The decision model's catalog id.
    pub model: String,
    pub level: DelegateLevel,
    /// The minimum confidence, in hundredths (80 to 99).
    pub confidence: u8,
    /// The user's exclusions as typed, a comma list.
    pub exclude: String,
    /// The row the cursor is on (the three choices, confidence, exclusions).
    pub cursor: usize,
    /// Why only annotate applies here, when it does.
    pub forbidden: Option<&'static str>,
}

/// What a key did.
#[derive(Debug, Clone, PartialEq)]
pub enum DelegKey {
    Stay,
    /// Esc: nothing saved.
    Close,
    Save(Delegation),
}

/// One line of the card, by how it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegLine {
    Title(String),
    Model(String),
    Blank,
    /// A choice row: its text, whether it is chosen, whether the cursor is
    /// on it, whether it cannot be chosen here.
    Choice {
        text: String,
        chosen: bool,
        focused: bool,
        muted: bool,
    },
    /// A value row (confidence, exclusions).
    Value {
        label: String,
        value: String,
        focused: bool,
    },
    Muted(String),
    Warning(String),
    /// A row the cursor stops on that is not a choice (the `/decide`
    /// card's `decision model:` row).
    Row {
        text: String,
        focused: bool,
    },
    /// A muted line under a choice, lined up with its text (the decision
    /// list's id and price).
    Sub(String),
}

fn pct(c: f32) -> u8 {
    (clamp_confidence(c) * 100.0).round() as u8
}

impl DelegationCard {
    /// The card for decision model `id` with the user's saved choice.
    pub fn new(id: &str, saved: &Delegation, forbidden: Option<&'static str>) -> DelegationCard {
        let level = if forbidden.is_some() {
            DelegateLevel::Annotate
        } else {
            saved.level
        };
        DelegationCard {
            model: id.to_string(),
            level,
            confidence: pct(saved.min_confidence),
            exclude: saved.exclude.join(", "),
            cursor: match level {
                DelegateLevel::Annotate => 0,
                DelegateLevel::Low => 1,
                DelegateLevel::Medium => 2,
            },
            forbidden,
        }
    }

    fn level_of(row: usize) -> Option<DelegateLevel> {
        match row {
            0 => Some(DelegateLevel::Annotate),
            1 => Some(DelegateLevel::Low),
            2 => Some(DelegateLevel::Medium),
            _ => None,
        }
    }

    /// Moves the cursor by `step` rows; on a choice row the choice follows
    /// it. While delegation is forbidden the two answer rows are skipped.
    fn step(&mut self, down: bool) {
        let mut next = self.cursor;
        loop {
            next = if down {
                (next + 1) % ROWS
            } else {
                (next + ROWS - 1) % ROWS
            };
            if self.forbidden.is_none() || !(1..=2).contains(&next) {
                break;
            }
        }
        self.cursor = next;
        if let Some(l) = Self::level_of(next) {
            self.level = l;
        }
    }

    /// The choice the card would save now.
    pub fn delegation(&self) -> Delegation {
        let mut exclude: Vec<String> = Vec::new();
        for e in self.exclude.split(',') {
            let e = e.trim();
            if !e.is_empty() && !exclude.iter().any(|x| x == e) {
                exclude.push(e.to_string());
            }
        }
        Delegation {
            level: if self.forbidden.is_some() {
                DelegateLevel::Annotate
            } else {
                self.level
            },
            min_confidence: f32::from(self.confidence) / 100.0,
            exclude,
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> DelegKey {
        let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        match k.code {
            KeyCode::Esc => DelegKey::Close,
            KeyCode::Enter => DelegKey::Save(self.delegation()),
            KeyCode::Down | KeyCode::Tab => {
                self.step(true);
                DelegKey::Stay
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.step(false);
                DelegKey::Stay
            }
            KeyCode::Left if self.cursor == CONFIDENCE_ROW => {
                let lo = pct(MIN_CONFIDENCE_FLOOR);
                self.confidence = self.confidence.saturating_sub(1).max(lo);
                DelegKey::Stay
            }
            KeyCode::Right if self.cursor == CONFIDENCE_ROW => {
                let hi = pct(MIN_CONFIDENCE_TOP);
                self.confidence = (self.confidence + 1).min(hi);
                DelegKey::Stay
            }
            KeyCode::Backspace if self.cursor == EXCLUDE_ROW => {
                self.exclude.pop();
                DelegKey::Stay
            }
            KeyCode::Char(c) if self.cursor == EXCLUDE_ROW && plain && !c.is_control() => {
                if self.exclude.chars().count() < EXCLUDE_MAX {
                    self.exclude.push(c);
                }
                DelegKey::Stay
            }
            KeyCode::Char('j') if plain => {
                self.step(true);
                DelegKey::Stay
            }
            KeyCode::Char('k') if plain => {
                self.step(false);
                DelegKey::Stay
            }
            _ => DelegKey::Stay,
        }
    }

    /// The card's lines, top to bottom.
    pub fn lines(&self) -> Vec<DelegLine> {
        let short = govrun_core::decision_short(&self.model);
        let mut v = vec![
            DelegLine::Title(format!("What may {short} do with asks?")),
            DelegLine::Model(format!(
                "{} · it reads each policy ask and rates its risk",
                self.model
            )),
            DelegLine::Blank,
        ];
        let choices = [
            "annotate (you answer every ask)",
            "answer low-risk asks",
            "answer low and medium",
        ];
        for (i, text) in choices.iter().enumerate() {
            v.push(DelegLine::Choice {
                text: text.to_string(),
                chosen: Self::level_of(i) == Some(self.level),
                focused: self.cursor == i,
                muted: self.forbidden.is_some() && i > 0,
            });
        }
        v.push(DelegLine::Blank);
        v.push(DelegLine::Value {
            label: "confidence".to_string(),
            value: format!("◂ {} ▸", govrun_core::hundredths(self.confidence)),
            focused: self.cursor == CONFIDENCE_ROW,
        });
        v.push(DelegLine::Value {
            label: "exclusions".to_string(),
            value: if self.exclude.is_empty() && self.cursor != EXCLUDE_ROW {
                "none of yours · type a comma list".to_string()
            } else {
                govrun_tui::sanitize(&self.exclude)
            },
            focused: self.cursor == EXCLUDE_ROW,
        });
        v.push(DelegLine::Muted(format!(
            "always kept for you: {CARD_EXCLUSIONS}"
        )));
        v.push(DelegLine::Blank);
        if let Some(why) = self.forbidden {
            v.push(DelegLine::Warning(format!("{why} · only annotate applies")));
        }
        v.push(DelegLine::Muted(
            "a timeout, an error, a refusal or a low confidence leaves the ask for you".to_string(),
        ));
        v.push(DelegLine::Muted(
            "saved to your user config, never the repository".to_string(),
        ));
        v
    }

    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        match self.cursor {
            CONFIDENCE_ROW => &[
                ("↑/↓", "row"),
                ("←/→", "confidence"),
                ("Enter", "save"),
                ("Esc", "keep"),
            ],
            EXCLUDE_ROW => &[
                ("↑/↓", "row"),
                ("type", "exclusions"),
                ("Enter", "save"),
                ("Esc", "keep"),
            ],
            _ => &[("↑/↓", "choose"), ("Enter", "save"), ("Esc", "keep")],
        }
    }

    /// The line the transcript gets on Esc.
    pub fn cancel_line(&self, saved: &Delegation) -> String {
        let short = govrun_core::decision_short(&self.model);
        match saved.level {
            DelegateLevel::Annotate => {
                format!(
                    "{short} annotates every ask · you answer them · /decide delegate changes it"
                )
            }
            l => format!(
                "{short} delegation unchanged · answers {} · /decide delegate changes it",
                l.word()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn the_choice_follows_the_cursor_and_confidence_stays_in_range() {
        let mut c = DelegationCard::new("jev-latest", &Delegation::default(), None);
        assert_eq!(c.level, DelegateLevel::Annotate);
        c.on_key(key(KeyCode::Down));
        assert_eq!(c.level, DelegateLevel::Low);
        c.on_key(key(KeyCode::Down));
        c.on_key(key(KeyCode::Down));
        for _ in 0..30 {
            c.on_key(key(KeyCode::Right));
        }
        assert_eq!(c.confidence, 99);
        for _ in 0..30 {
            c.on_key(key(KeyCode::Left));
        }
        assert_eq!(c.confidence, 80);
        // The confidence row leaves the choice where it was.
        assert_eq!(c.level, DelegateLevel::Medium);
    }

    #[test]
    fn a_forbidden_card_only_offers_annotate() {
        let saved = Delegation {
            level: DelegateLevel::Low,
            ..Delegation::default()
        };
        let mut c = DelegationCard::new("jev-latest", &saved, Some("no"));
        assert_eq!(c.level, DelegateLevel::Annotate);
        c.on_key(key(KeyCode::Down));
        assert_eq!(c.cursor, CONFIDENCE_ROW);
        let DelegKey::Save(d) = c.on_key(key(KeyCode::Enter)) else {
            panic!()
        };
        assert_eq!(d.level, DelegateLevel::Annotate);
    }
}
