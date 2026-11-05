//! Where the mouse is: every clickable region of the last frame, recorded
//! while it was drawn, so a click lands on exactly what the user sees.

use ratatui::layout::Rect;
use uuid::Uuid;

/// A footer chip's action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterKey {
    /// The GovRun-mode key the chip names (`n`, `s`, `q`, ...).
    Key(char),
    /// `Ctrl-G back to GovRun` in terminal mode.
    Back,
}

/// What lies under a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A rail card (any of its three lines).
    RailCard(Uuid),
    /// The `DONE (n) ▸/▾` header.
    DoneToggle,
    /// The rest of the rail: scrolls it.
    Rail,
    /// The rail's `› new terminal` row: a card dropped there opens in a
    /// new terminal window.
    NewTerminal,
    /// A stage tab in the strip, by tile index.
    Tab(usize),
    /// A dimmed strip tab for a running agent no tile shows: a click
    /// shows it in the focused tile.
    HiddenTab(Uuid),
    /// The strip's `+ new` tab.
    NewTab,
    /// The rail's `n  run another engine` line: opens the form, on the
    /// engine whose word was clicked when one was.
    NewAgent(Option<govrun_core::EngineId>),
    /// A pane, by tile index.
    Pane(usize),
    /// The inspector's watch feed: scrolls it.
    Watch,
    /// The rest of the inspector.
    Inspector,
    /// The governance column: scrolls it.
    Column,
    /// A footer chip.
    Footer(FooterKey),
    /// A form field: 1 model, 2 prompt, 3 name.
    FormField(usize),
    /// An engine chip in the form, by choice index (0 is `auto`).
    EngineChip(usize),
    /// The rest of the form.
    Form,
    /// The help overlay.
    Help,
    /// The rule on the rail's right edge (its frame's border and the
    /// gutter after it): dragged, it resizes the rail.
    RailRule,
    /// The rule on the governance column's left edge (the gutter before
    /// it and its frame's border): dragged, it resizes the column.
    ColumnRule,
}

/// The regions of one frame, in drawing order: a later region is on top.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HitMap {
    regions: Vec<(Rect, Target)>,
}

impl HitMap {
    pub fn push(&mut self, r: Rect, t: Target) {
        if r.width > 0 && r.height > 0 {
            self.regions.push((r, t));
        }
    }

    /// The target at column `x`, row `y`: the last region drawn there.
    pub fn at(&self, x: u16, y: u16) -> Option<Target> {
        self.regions
            .iter()
            .rev()
            .find(|(r, _)| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
            .map(|(_, t)| *t)
    }

    /// The first region of `t`, for tests and for forwarding clicks
    /// relative to a pane.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn rect_of(&self, t: Target) -> Option<Rect> {
        self.regions.iter().find(|(_, x)| *x == t).map(|(r, _)| *r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_region_drawn_wins() {
        let mut m = HitMap::default();
        m.push(Rect::new(0, 0, 10, 10), Target::Rail);
        m.push(Rect::new(0, 2, 10, 3), Target::DoneToggle);
        m.push(Rect::new(0, 0, 0, 5), Target::Help);
        assert_eq!(m.at(3, 3), Some(Target::DoneToggle));
        assert_eq!(m.at(3, 6), Some(Target::Rail));
        assert_eq!(m.at(10, 3), None);
        assert_eq!(m.rect_of(Target::Help), None, "empty rects are skipped");
    }
}
