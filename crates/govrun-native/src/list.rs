//! One list overlay for every command that takes a choice: the provider
//! and model lists, the command palette, `/mode`, `/resume`, `/compact`,
//! `/memory` and `/audit`. Arrows move and wrap, typing filters (where
//! the list allows it), Backspace edits the filter, Enter picks and Esc
//! closes. Header rows group the rows and are never selected.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Which list is open: what a pick means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListKind {
    /// `/provider`.
    Provider,
    /// `/model`, or the model list after a provider: `save` writes the
    /// choice to the policy.
    Model { save: bool },
    /// `/` and a prefix: the commands.
    Palette,
    /// `/mode`: observe or enforce.
    Mode,
    /// `/effort`: the provider's default or one of the four levels.
    Effort,
    /// `/resume`: the workspace's sessions.
    Resume,
    /// `/compact`: apply, dry run, keep a topic, auto point.
    Compact,
    /// `/compact` → `auto`: where automatic compaction starts.
    CompactPct,
    /// `/memory`: the remembered facts.
    Memory,
    /// `/audit`: the last events.
    Audit,
    /// `/agents`: the team's members.
    Agents,
    /// `/precedent`: similar past tasks.
    Precedent,
    /// `/notes`: the session's working notes.
    Notes,
    /// `/learn`: proposals from past sessions.
    Learn,
    /// `/run`: the workspace's plans.
    Plans,
    /// `@` in the input: the workspace's files.
    Mention,
    /// `/app`: the SecureVector app's state; `r` looks for it again.
    App,
    /// `/mcp`: the MCP servers; `e` on/off, `r` remove (y/n), `t` test.
    Mcp,
    /// `/prices`: all providers, or the ones Enter marks.
    Prices,
    /// After `/prices`'s table: apply all, the marked providers, or skip.
    PricesApply,
}

/// One row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ListRow {
    /// What a pick returns (a model id, a command, a session id).
    pub key: String,
    /// The row's main text.
    pub label: String,
    /// Muted text after the label.
    pub note: String,
    /// This build can act on it; a disabled row is muted.
    pub enabled: bool,
    /// A group header: drawn muted, never selected.
    pub header: bool,
    /// The group the row belongs to (the header's label), for filtering
    /// and for Left/Right.
    pub group: String,
    /// The current value (`/mode`, the auto point).
    pub marked: bool,
    /// Why a disabled row cannot be picked, said when Enter is pressed on
    /// it (`key: DEEPSEEK_API_KEY not set ...`); empty for the default
    /// `not in this build` line.
    pub why: String,
    /// Disabled only because its key (or AWS credentials) is not set:
    /// Enter picks it anyway and the "key needed" card opens.
    pub key_needed: bool,
}

impl ListRow {
    /// A plain enabled row.
    pub fn item(key: &str, label: &str, note: &str) -> ListRow {
        ListRow {
            key: key.to_string(),
            label: label.to_string(),
            note: note.to_string(),
            enabled: true,
            ..ListRow::default()
        }
    }

    /// A group header.
    pub fn header(label: &str) -> ListRow {
        ListRow {
            label: label.to_string(),
            group: label.to_string(),
            header: true,
            ..ListRow::default()
        }
    }

    fn matches(&self, filter: &str) -> bool {
        if filter.is_empty() {
            return true;
        }
        let f = filter.to_lowercase();
        [&self.key, &self.label, &self.group, &self.note]
            .iter()
            .any(|s| s.to_lowercase().contains(&f))
    }
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListOutcome {
    /// Nothing for the caller (the selection or the filter changed).
    Stay,
    /// Esc: the list closes.
    Close,
    /// Enter on an enabled row.
    Pick(ListRow),
    /// Enter on a disabled row: the list stays open.
    Denied(ListRow),
    /// A letter on a list that does not filter (a row action such as
    /// `x`).
    Key(char, ListRow),
}

/// The list overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct ListOverlay {
    pub title: String,
    pub rows: Vec<ListRow>,
    pub filter: String,
    /// The selected row, an index into `rows`.
    pub at: usize,
    pub kind: ListKind,
    /// Typing filters the rows.
    pub filterable: bool,
    /// Arrows reach disabled rows too (the provider list); otherwise they
    /// move over enabled rows and Left/Right reach the others.
    pub any_row: bool,
    /// The filter matches the start of a row's key or label (`h` is
    /// `high`), not anywhere in it.
    pub prefix: bool,
    /// The filter matches the row's key in order, gaps allowed (`cmp`
    /// finds `/compact`); the palette's match.
    pub fuzzy: bool,
    /// The caller ranks the rows for the filter itself (the `@` list):
    /// every row is shown as given.
    pub ranked: bool,
    /// Lines always drawn at the bottom of the list, whatever the filter
    /// and the scroll (the model list's price note).
    pub footer: Vec<String>,
}

impl ListOverlay {
    pub fn new(kind: ListKind, title: &str, rows: Vec<ListRow>) -> ListOverlay {
        let mut l = ListOverlay {
            title: title.to_string(),
            rows,
            filter: String::new(),
            at: 0,
            kind,
            filterable: false,
            any_row: false,
            prefix: false,
            fuzzy: false,
            ranked: false,
            footer: Vec::new(),
        };
        l.at = l
            .rows
            .iter()
            .position(|r| r.marked && !r.header)
            .unwrap_or(0);
        l.settle();
        l
    }

    /// Typing filters this list.
    pub fn filtering(mut self) -> ListOverlay {
        self.filterable = true;
        self
    }

    /// The filter matches from the start of a key or a label.
    pub fn by_prefix(mut self) -> ListOverlay {
        self.prefix = true;
        self.settle();
        self
    }

    /// The filter matches a key in order, gaps allowed.
    pub fn by_fuzzy(mut self) -> ListOverlay {
        self.fuzzy = true;
        self.settle();
        self
    }

    /// The caller ranks the rows for the filter; all are shown.
    pub fn ranked(mut self) -> ListOverlay {
        self.ranked = true;
        self
    }

    /// True when row `r` matches the filter.
    fn shows(&self, r: &ListRow) -> bool {
        if self.ranked {
            return true;
        }
        if self.fuzzy && !self.filter.is_empty() {
            return fuzzy_match(&r.key, &self.filter);
        }
        if !self.prefix || self.filter.is_empty() {
            return r.matches(&self.filter);
        }
        let f = self.filter.to_lowercase();
        [&r.key, &r.label]
            .iter()
            .any(|s| s.to_lowercase().starts_with(&f))
    }

    /// Arrows reach disabled rows.
    pub fn over_every_row(mut self) -> ListOverlay {
        self.any_row = true;
        self.settle();
        self
    }

    /// Lines drawn at the bottom, always visible.
    pub fn with_footer(mut self, lines: &[&str]) -> ListOverlay {
        self.footer = lines.iter().map(|l| l.to_string()).collect();
        self
    }

    /// Selects `key` when a row has it.
    pub fn select(mut self, key: &str) -> ListOverlay {
        if let Some(i) = self.rows.iter().position(|r| !r.header && r.key == key) {
            self.at = i;
        }
        self
    }

    /// Sets the filter and moves the selection onto a shown row.
    pub fn with_filter(mut self, filter: &str) -> ListOverlay {
        self.filter = filter.to_string();
        self.settle();
        self
    }

    /// The rows shown: those matching the filter, with the headers of
    /// their groups.
    pub fn visible(&self) -> Vec<usize> {
        let groups: Vec<&str> = self
            .rows
            .iter()
            .filter(|r| !r.header && self.shows(r))
            .map(|r| r.group.as_str())
            .collect();
        (0..self.rows.len())
            .filter(|&i| {
                let r = &self.rows[i];
                if r.header {
                    groups.contains(&r.group.as_str())
                } else {
                    self.shows(r)
                }
            })
            .collect()
    }

    /// (matching rows, all rows), headers not counted.
    pub fn count(&self) -> (usize, usize) {
        let all = self.rows.iter().filter(|r| !r.header).count();
        let shown = self
            .rows
            .iter()
            .filter(|r| !r.header && self.shows(r))
            .count();
        (shown, all)
    }

    pub(crate) fn selectable(&self, i: usize) -> bool {
        let r = &self.rows[i];
        !r.header && (r.enabled || self.any_row)
    }

    /// The rows the arrows move over.
    fn stops(&self) -> Vec<usize> {
        let shown = self.visible();
        let s: Vec<usize> = shown
            .iter()
            .copied()
            .filter(|i| self.selectable(*i))
            .collect();
        if s.is_empty() {
            // Nothing enabled matches: the arrows still reach every row.
            shown
                .into_iter()
                .filter(|i| !self.rows[*i].header)
                .collect()
        } else {
            s
        }
    }

    /// Keeps the selection on a shown row; a row whose key is the filter
    /// (`mode` for `/mode`) wins.
    fn settle(&mut self) {
        let stops = self.stops();
        if !self.filter.is_empty()
            && let Some(exact) = stops.iter().copied().find(|i| {
                let k = self.rows[*i].key.trim_start_matches('/');
                k.eq_ignore_ascii_case(self.filter.trim_start_matches('/'))
            })
        {
            self.at = exact;
            return;
        }
        if !stops.contains(&self.at)
            && let Some(first) = stops.first()
        {
            self.at = *first;
        }
    }

    /// The selected row, when one is shown.
    pub fn selected(&self) -> Option<&ListRow> {
        self.visible()
            .contains(&self.at)
            .then(|| &self.rows[self.at])
            .filter(|r| !r.header)
    }

    /// One stop forward or back, wrapping.
    pub fn step(&mut self, forward: bool) {
        let stops = self.stops();
        if stops.is_empty() {
            return;
        }
        let n = stops.len();
        let at = stops.iter().position(|i| *i == self.at);
        self.at = stops[match (at, forward) {
            (None, _) => 0,
            (Some(p), true) => (p + 1) % n,
            (Some(p), false) => (p + n - 1) % n,
        }];
    }

    /// Jumps `by` stops, stopping at the ends.
    fn jump(&mut self, by: isize) {
        let stops = self.stops();
        if stops.is_empty() {
            return;
        }
        let at = stops.iter().position(|i| *i == self.at).unwrap_or(0) as isize;
        let to = (at + by).clamp(0, stops.len() as isize - 1) as usize;
        self.at = stops[to];
    }

    /// Left/Right: the first row of the previous or next group (disabled
    /// rows included, so every group can be reached); without groups, one
    /// step.
    pub fn jump_group(&mut self, forward: bool) {
        let shown = self.visible();
        let heads: Vec<usize> = shown
            .iter()
            .copied()
            .filter(|i| self.rows[*i].header)
            .collect();
        if heads.is_empty() {
            self.step(forward);
            return;
        }
        let firsts: Vec<usize> = heads
            .iter()
            .filter_map(|h| {
                shown
                    .iter()
                    .copied()
                    .find(|i| *i > *h && !self.rows[*i].header)
            })
            .collect();
        let group_of = |i: usize| heads.iter().rposition(|h| *h < i).unwrap_or(0);
        let g = group_of(self.at);
        let n = firsts.len();
        if n == 0 {
            return;
        }
        let next = if forward {
            (g + 1) % n
        } else {
            (g + n - 1) % n
        };
        self.at = firsts[next];
    }

    /// Handles one key.
    pub fn on_key(&mut self, k: KeyEvent) -> ListOutcome {
        if matches!(k.kind, KeyEventKind::Release | KeyEventKind::Repeat) {
            return ListOutcome::Stay;
        }
        let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        match k.code {
            KeyCode::Esc => return ListOutcome::Close,
            KeyCode::Enter => {
                return match self.selected().cloned() {
                    Some(r) if r.enabled => ListOutcome::Pick(r),
                    Some(r) => ListOutcome::Denied(r),
                    None => ListOutcome::Stay,
                };
            }
            KeyCode::Up | KeyCode::BackTab => self.step(false),
            KeyCode::Down | KeyCode::Tab => self.step(true),
            KeyCode::Left => self.jump_group(false),
            KeyCode::Right => self.jump_group(true),
            KeyCode::PageUp => self.jump(-10),
            KeyCode::PageDown => self.jump(10),
            KeyCode::Home => self.jump(-(self.rows.len() as isize)),
            KeyCode::End => self.jump(self.rows.len() as isize),
            KeyCode::Backspace if self.filterable => {
                self.filter.pop();
                self.settle();
            }
            KeyCode::Char(c) if plain && self.filterable => {
                self.filter.push(c);
                self.settle();
            }
            KeyCode::Char('k') if plain => self.step(false),
            KeyCode::Char('j') if plain => self.step(true),
            KeyCode::Char(c) if plain => {
                if let Some(r) = self.selected().cloned() {
                    return ListOutcome::Key(c, r);
                }
            }
            _ => {}
        }
        ListOutcome::Stay
    }
}

/// `filter`'s characters appear in `name` in order (case ignored; a
/// leading `/` in either is not needed).
pub fn fuzzy_match(name: &str, filter: &str) -> bool {
    let name = name.trim_start_matches('/').to_lowercase();
    let mut it = name.chars();
    filter
        .trim_start_matches('/')
        .to_lowercase()
        .chars()
        .all(|c| it.any(|n| n == c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::from(c)
    }

    fn grouped() -> ListOverlay {
        let mut rows = vec![ListRow::header("Anthropic · this build")];
        for id in ["claude-a", "claude-haiku", "claude-z"] {
            let mut r = ListRow::item(id, id, "");
            r.group = "Anthropic · this build".into();
            rows.push(r);
        }
        rows.push(ListRow::header("OpenAI-compatible · not in this build"));
        for id in ["gpt-x", "gpt-haiku-ish"] {
            let mut r = ListRow::item(id, id, "not in this build");
            r.enabled = false;
            r.group = "OpenAI-compatible · not in this build".into();
            rows.push(r);
        }
        ListOverlay::new(ListKind::Model { save: false }, "pick a model", rows).filtering()
    }

    #[test]
    fn arrows_skip_headers_and_wrap_over_enabled_rows() {
        let mut l = grouped();
        assert_eq!(l.selected().unwrap().key, "claude-a");
        l.on_key(key(KeyCode::Up));
        assert_eq!(l.selected().unwrap().key, "claude-z", "wraps");
        l.on_key(key(KeyCode::Down));
        assert_eq!(l.selected().unwrap().key, "claude-a");
        // Left/Right jump groups, disabled ones included.
        l.on_key(key(KeyCode::Right));
        assert_eq!(l.selected().unwrap().key, "gpt-x");
        assert_eq!(
            l.on_key(key(KeyCode::Enter)),
            ListOutcome::Denied(l.rows[5].clone())
        );
        l.on_key(key(KeyCode::Right));
        assert_eq!(l.selected().unwrap().key, "claude-a");
        let repeat = KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key(KeyCode::Down)
        };
        l.on_key(repeat);
        assert_eq!(
            l.selected().unwrap().key,
            "claude-a",
            "a repeat never moves"
        );
    }

    #[test]
    fn typing_filters_and_backspace_edits() {
        let mut l = grouped();
        for c in "haiku".chars() {
            l.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(l.count(), (2, 5));
        assert_eq!(l.selected().unwrap().key, "claude-haiku");
        let shown: Vec<&str> = l
            .visible()
            .iter()
            .map(|i| l.rows[*i].label.as_str())
            .collect();
        assert_eq!(
            shown,
            [
                "Anthropic · this build",
                "claude-haiku",
                "OpenAI-compatible · not in this build",
                "gpt-haiku-ish"
            ]
        );
        for _ in 0..5 {
            l.on_key(key(KeyCode::Backspace));
        }
        assert_eq!(l.count(), (5, 5));
        assert!(matches!(
            l.on_key(key(KeyCode::Enter)),
            ListOutcome::Pick(_)
        ));
        assert_eq!(l.on_key(key(KeyCode::Esc)), ListOutcome::Close);
    }

    #[test]
    fn a_list_that_does_not_filter_hands_letters_to_the_caller() {
        let mut l = ListOverlay::new(
            ListKind::Memory,
            "memory",
            vec![
                ListRow::item("f1", "fact one", ""),
                ListRow::item("f2", "fact two", ""),
            ],
        );
        l.on_key(key(KeyCode::Char('j')));
        assert_eq!(l.selected().unwrap().key, "f2");
        assert_eq!(
            l.on_key(key(KeyCode::Char('x'))),
            ListOutcome::Key('x', l.rows[1].clone())
        );
    }
}
