//! The decision list: `/decide model`, and Enter on row 1 of the `/decide`
//! card. A card headed `decision model` with one row per decision model
//! the catalog's `[[decision]]` rows sell, GPT-6 Luna first, then Jev,
//! then `off`. Each row names the vendor and the key variable and says
//! whether the key is set; the line under it is the id and the price.
//! A model sold in more than one version (Jev: latest, preview) has ←/→
//! on its row. Enter picks the row; Esc closes the card.

use crossterm::event::{KeyCode, KeyEvent};

use crate::delegcard::DelegLine;

/// The card's heading.
pub const TITLE: &str = "decision model";

/// One version of a decision model (`jev-latest`, `jev-preview`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// `latest` or `preview`; empty for a model sold in one version.
    pub label: String,
    /// The catalog id.
    pub id: String,
    /// The catalog's price line.
    pub price: String,
}

/// One row: a decision model and its versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// `GPT-6 Luna`, `Jev`.
    pub name: String,
    /// `OpenAI`, `TypeSafe`.
    pub vendor: String,
    /// The variable its key is read from.
    pub var: String,
    pub key_set: bool,
    pub versions: Vec<Version>,
    /// The version shown, an index into `versions`.
    pub at: usize,
}

impl Entry {
    fn id(&self) -> &str {
        &self.versions[self.at].id
    }

    fn holds(&self, id: &str) -> bool {
        self.versions.iter().any(|v| v.id == id)
    }
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickKey {
    Stay,
    Close,
    /// Enter: a decision model's id, or `None` for `off`.
    Pick(Option<String>),
}

/// The card's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionList {
    pub entries: Vec<Entry>,
    /// The row under the cursor; `entries.len()` is `off`.
    pub cursor: usize,
    /// The decision slot when the card opened.
    pub current: Option<String>,
}

/// A model's family and version from its id: `jev-latest` is (`jev`,
/// `latest`), `gpt-6-luna` is (`gpt-6-luna`, ``).
fn family(id: &str) -> (&str, &str) {
    for v in ["latest", "preview"] {
        if let Some(f) = id.strip_suffix(&format!("-{v}")) {
            return (f, v);
        }
    }
    (id, "")
}

/// The name a family is sold under.
fn name_of(family: &str) -> String {
    match family {
        "jev" => "Jev".to_string(),
        "gpt-6-luna" => "GPT-6 Luna".to_string(),
        other => other.to_string(),
    }
}

/// The vendor's name.
fn vendor_of(provider: &str) -> String {
    match provider {
        "openai" => "OpenAI".to_string(),
        "typesafe" => "TypeSafe AI".to_string(),
        other => other.to_string(),
    }
}

/// The list order: OpenAI's model first, then TypeSafe's, then any other.
fn rank(provider: &str) -> u8 {
    match provider {
        "openai" => 0,
        "typesafe" => 1,
        _ => 2,
    }
}

impl DecisionList {
    /// The card from `catalog`'s decision rows; `env` reads a key
    /// variable, `key_var` names the variable a row reads its key from,
    /// `current` is the decision slot.
    pub fn new(
        catalog: &govrun_provider::Catalog,
        env: &dyn Fn(&str) -> Option<String>,
        key_var: &dyn Fn(&govrun_provider::DecisionInfo) -> String,
        current: Option<&str>,
    ) -> DecisionList {
        let mut groups: Vec<(u8, String, Entry)> = Vec::new();
        for d in catalog.decisions() {
            let (fam, label) = family(&d.id);
            let version = Version {
                label: label.to_string(),
                id: d.id.clone(),
                price: d.price_text(),
            };
            if let Some((_, _, e)) = groups
                .iter_mut()
                .find(|(_, f, e)| f == fam && e.vendor == vendor_of(&d.provider))
            {
                e.versions.push(version);
                continue;
            }
            let var = key_var(d);
            let key_set = env(&var).is_some_and(|v| !v.trim().is_empty());
            groups.push((
                rank(&d.provider),
                fam.to_string(),
                Entry {
                    name: name_of(fam),
                    vendor: vendor_of(&d.provider),
                    var,
                    key_set,
                    versions: vec![version],
                    at: 0,
                },
            ));
        }
        // Stable: the catalog's order within a vendor.
        groups.sort_by_key(|(r, _, _)| *r);
        let mut entries: Vec<Entry> = groups.into_iter().map(|(_, _, e)| e).collect();
        let mut cursor = 0;
        if let Some(id) = current {
            for (i, e) in entries.iter_mut().enumerate() {
                if let Some(v) = e.versions.iter().position(|v| v.id == id) {
                    e.at = v;
                    cursor = i;
                }
            }
        }
        DecisionList {
            entries,
            cursor,
            current: current.map(str::to_string),
        }
    }

    fn rows(&self) -> usize {
        self.entries.len() + 1
    }

    /// The id under the cursor; `None` on `off`.
    pub fn selected(&self) -> Option<String> {
        self.entries.get(self.cursor).map(|e| e.id().to_string())
    }

    pub fn on_key(&mut self, k: KeyEvent) -> PickKey {
        let n = self.rows();
        match k.code {
            KeyCode::Esc => PickKey::Close,
            KeyCode::Enter => PickKey::Pick(self.selected()),
            KeyCode::Down | KeyCode::Tab => {
                self.cursor = (self.cursor + 1) % n;
                PickKey::Stay
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.cursor = (self.cursor + n - 1) % n;
                PickKey::Stay
            }
            KeyCode::Left | KeyCode::Right => {
                if let Some(e) = self.entries.get_mut(self.cursor) {
                    let m = e.versions.len();
                    e.at = if k.code == KeyCode::Right {
                        (e.at + 1) % m
                    } else {
                        (e.at + m - 1) % m
                    };
                }
                PickKey::Stay
            }
            _ => PickKey::Stay,
        }
    }

    /// The card's lines, top to bottom (drawn like the delegation card).
    pub fn lines(&self) -> Vec<DelegLine> {
        let mut v = vec![DelegLine::Title(TITLE.to_string()), DelegLine::Blank];
        let current = self.current.as_deref();
        for (i, e) in self.entries.iter().enumerate() {
            let key = if e.key_set { "key set" } else { "key not set" };
            v.push(DelegLine::Choice {
                text: format!("{} · {} · {} · {key}", e.name, e.vendor, e.var),
                chosen: current.is_some_and(|c| e.holds(c)),
                focused: self.cursor == i,
                muted: false,
            });
            let ver = &e.versions[e.at];
            let head = if e.versions.len() > 1 {
                format!("◂ {} ▸ {}", ver.label, ver.id)
            } else {
                ver.id.clone()
            };
            v.push(DelegLine::Sub(format!("{head} · {}", ver.price)));
        }
        v.push(DelegLine::Choice {
            text: "off · the LLM alone".to_string(),
            chosen: current.is_none(),
            focused: self.cursor == self.entries.len(),
            muted: false,
        });
        v.push(DelegLine::Blank);
        v.push(DelegLine::Muted(
            "it answers with a choice, yes/no or a score, never text · a key not set opens the key card"
                .to_string(),
        ));
        v
    }

    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        match self.entries.get(self.cursor) {
            Some(e) if e.versions.len() > 1 => &[
                ("↑/↓", "row"),
                ("←/→", "latest or preview"),
                ("Enter", "pick"),
                ("Esc", "close"),
            ],
            _ => &[("↑/↓", "row"), ("Enter", "pick"), ("Esc", "close")],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn card(current: Option<&str>) -> DecisionList {
        let env = |k: &str| (k == "TYPESAFE_API_KEY").then(|| "k".to_string());
        DecisionList::new(
            &govrun_provider::Catalog::bundled(),
            &env,
            &|d: &govrun_provider::DecisionInfo| d.key_env.clone(),
            current,
        )
    }

    #[test]
    fn gpt_6_luna_then_jev_then_off_and_left_right_reach_jev_preview() {
        let mut c = card(None);
        let names: Vec<&str> = c.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["GPT-6 Luna", "Jev"]);
        assert_eq!(c.selected().as_deref(), Some("gpt-6-luna"));
        let rows: Vec<String> = c
            .lines()
            .into_iter()
            .filter_map(|l| match l {
                DelegLine::Choice { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                "GPT-6 Luna · OpenAI · OPENAI_API_KEY · key not set",
                "Jev · TypeSafe AI · TYPESAFE_API_KEY · key set",
                "off · the LLM alone",
            ]
        );
        c.on_key(key(KeyCode::Down));
        assert_eq!(c.selected().as_deref(), Some("jev-latest"));
        c.on_key(key(KeyCode::Right));
        assert_eq!(
            c.on_key(key(KeyCode::Enter)),
            PickKey::Pick(Some("jev-preview".into()))
        );
        c.on_key(key(KeyCode::Down));
        assert_eq!(c.on_key(key(KeyCode::Enter)), PickKey::Pick(None));
        // The slot's model is where the cursor starts.
        assert_eq!(
            card(Some("jev-preview")).selected().as_deref(),
            Some("jev-preview")
        );
    }
}
