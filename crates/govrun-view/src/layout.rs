//! Where each region of the view goes, in cells.

use ratatui::layout::Rect;

/// The smallest terminal the view's regions can be laid out in (see
/// [`drawable`]); the view opens only from [`FLOOR_COLS`] x [`FLOOR_ROWS`].
pub const MIN_COLS: u16 = 80;
pub const MIN_ROWS: u16 = 24;
/// The smallest terminal plain `govrun` opens the view in: wide enough
/// for the governance column beside a native-harness tile that still
/// draws the full harness (its drawer, `?`, the `/model` picker, the
/// model line and the footer hints), and tall enough for those overlays.
/// Below it the harness runs alone and says why (see [`fits`]).
pub const FLOOR_COLS: u16 = COLUMN_FROM;
pub const FLOOR_ROWS: u16 = 30;
/// The narrowest slot (gutter and border included) a native-harness tile
/// keeps: 80 columns inside, the width its status line and footer hints
/// need. A split that would leave one narrower is not made, and the rail
/// makes way for the tile (see [`rail_beside_native`]).
pub const NATIVE_TILE_COLS: u16 = 84;
/// The shortest slot a native-harness tile keeps: what it gets at
/// [`FLOOR_ROWS`] (the header, the strip and the footer take three rows).
pub const NATIVE_TILE_ROWS: u16 = FLOOR_ROWS - 3;
/// Width of the task rail at 100 to 139 columns, not counting the
/// separator column after it.
pub const RAIL_WIDTH: u16 = 32;
/// The compact rail, below 100 columns.
pub const RAIL_WIDTH_COMPACT: u16 = 20;
/// The wide rail, from 140 columns.
pub const RAIL_WIDTH_WIDE: u16 = 40;
/// Terminals narrower than this get the compact rail.
pub const RAIL_COMPACT_BELOW: u16 = 100;
/// Terminals at least this wide get the wide rail.
pub const RAIL_WIDE_FROM: u16 = 140;
/// Height of the inspector on its WATCH tab, including its tab row.
pub const WATCH_ROWS: u16 = 8;
/// The taller watch tab.
pub const WATCH_ROWS_TALL: u16 = 16;
/// The smallest watch tab: tab row, table header and one row.
pub const WATCH_ROWS_MIN: u16 = 3;
/// A pane in a single-row tiling keeps at least this many rows (gutter
/// and border included); a pane in a two-row tiling keeps half.
pub const MIN_PANE_ROWS: u16 = 14;
/// Height of the inspector on its GOVERNANCE tab, including its tab row.
pub const GOVERNANCE_ROWS: u16 = 8;
/// Below this width the governance tab is one summary line, and the
/// stages lose their gutter and border.
pub const GOVERNANCE_FULL_COLS: u16 = 100;
/// Below this height the watch tab starts at its smallest.
pub const WATCH_DEFAULT_ROWS: u16 = 30;
/// Cells between a stage and whatever is around it.
pub const STAGE_GUTTER: u16 = 1;
/// Side-by-side panes are at least this wide; narrower, two panes stack.
pub const MIN_PANE_COLS: u16 = 36;
/// The most panes tiled at once.
pub const MAX_PANES: usize = 4;
/// The narrowest tile a split makes, in columns (slot, gutter included).
pub const MIN_TILE_COLS: u16 = 40;
/// The shortest tile a split makes, in rows (slot, gutter included).
pub const MIN_TILE_ROWS: u16 = 10;
/// Grid tiles narrower than this with the governance column on make the
/// column collapse on its own (a coding harness wraps its chrome there).
pub const GRID_TILE_COLS: u16 = 56;
/// Terminals at least this wide get the governance column on the right.
pub const COLUMN_FROM: u16 = 120;
/// The governance column's width from 120 columns.
pub const COLUMN_WIDTH: u16 = 32;
/// The governance column's width from [`RAIL_WIDE_FROM`] columns.
pub const COLUMN_WIDTH_WIDE: u16 = 36;

/// The governance column's width for a terminal `cols` wide, or `None`
/// when it is too narrow for one.
pub fn column_width(cols: u16) -> Option<u16> {
    if cols >= RAIL_WIDE_FROM {
        Some(COLUMN_WIDTH_WIDE)
    } else if cols >= COLUMN_FROM {
        Some(COLUMN_WIDTH)
    } else {
        None
    }
}

/// The narrowest and widest rail a preference sets (`[launcher]
/// rail_width`, a drag of the rail's rule, `[` and `]`).
pub const RAIL_PREF_MIN: u16 = 16;
/// See [`RAIL_PREF_MIN`].
pub const RAIL_PREF_MAX: u16 = 60;
/// The narrowest and widest governance column a preference sets
/// (`[launcher] governance_width`).
pub const COLUMN_PREF_MIN: u16 = 24;
/// See [`COLUMN_PREF_MIN`].
pub const COLUMN_PREF_MAX: u16 = 60;
/// What a width preference always leaves the panes (gutters included):
/// the width the defaults leave them at [`COLUMN_FROM`]. Beside a
/// native-harness tile it is [`NATIVE_TILE_COLS`].
pub const PREF_PANES_MIN: u16 = 54;

/// The rail and governance column widths the user chose; `None` keeps
/// the terminal's default ([`rail_width`], [`column_width`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Widths {
    pub rail: Option<u16>,
    pub column: Option<u16>,
    /// A native-harness tile is drawn: the panes keep
    /// [`NATIVE_TILE_COLS`] rather than [`PREF_PANES_MIN`].
    pub native: bool,
}

/// A rail preference inside [`RAIL_PREF_MIN`]..=[`RAIL_PREF_MAX`].
pub fn clamp_rail(w: u16) -> u16 {
    w.clamp(RAIL_PREF_MIN, RAIL_PREF_MAX)
}

/// A column preference inside [`COLUMN_PREF_MIN`]..=[`COLUMN_PREF_MAX`].
pub fn clamp_column(w: u16) -> u16 {
    w.clamp(COLUMN_PREF_MIN, COLUMN_PREF_MAX)
}

/// The rail and the governance column on a terminal `cols` wide with the
/// preferences in `widths` (the column counted only when `column` is
/// shown). A preference applies where the terminal has the default it
/// replaces (the rail from [`RAIL_COMPACT_BELOW`], the column from
/// [`COLUMN_FROM`]); where the two would leave the panes under their
/// minimum the column's preference gives way first, then the rail's, and
/// when even their smallest does not fit the defaults apply. With no
/// preference this is ([`rail_width`], [`column_width`]) exactly.
pub fn resolve_widths(cols: u16, widths: Widths, column: bool) -> (u16, Option<u16>) {
    let rail_def = rail_width(cols);
    let col_def = column_width(cols);
    let mut rail = widths
        .rail
        .filter(|_| cols >= RAIL_COMPACT_BELOW)
        .map_or(rail_def, clamp_rail);
    let mut col = col_def.map(|d| widths.column.map_or(d, clamp_column));
    let min = if widths.native {
        NATIVE_TILE_COLS
    } else {
        PREF_PANES_MIN
    };
    let taken = |rail: u16, col: Option<u16>| {
        u32::from(rail) + 1 + col.filter(|_| column).map_or(0, |c| u32::from(c) + 1)
    };
    let mut short = (taken(rail, col) + u32::from(min)).saturating_sub(u32::from(cols));
    if short > 0
        && column
        && widths.column.is_some()
        && let Some(c) = col
    {
        let give = short.min(u32::from(c.saturating_sub(COLUMN_PREF_MIN)));
        col = Some(c - give as u16);
        short -= give;
    }
    if short > 0 && widths.rail.is_some() && cols >= RAIL_COMPACT_BELOW {
        let give = short.min(u32::from(rail.saturating_sub(RAIL_PREF_MIN)));
        rail -= give as u16;
        short -= give;
    }
    if short > 0 {
        return (rail_def, col_def);
    }
    (rail, col)
}

/// The rail width for a terminal `cols` wide.
pub fn rail_width(cols: u16) -> u16 {
    if cols < RAIL_COMPACT_BELOW {
        RAIL_WIDTH_COMPACT
    } else if cols >= RAIL_WIDE_FROM {
        RAIL_WIDTH_WIDE
    } else {
        RAIL_WIDTH
    }
}

/// True when a `cols` x `rows` terminal is at least the view's floor
/// ([`FLOOR_COLS`] x [`FLOOR_ROWS`]): plain `govrun` opens the view;
/// smaller, the harness runs alone.
pub fn fits(cols: u16, rows: u16) -> bool {
    cols >= FLOOR_COLS && rows >= FLOOR_ROWS
}

/// True when the view's regions can be laid out at all (at least
/// [`MIN_COLS`] x [`MIN_ROWS`]): an open view shrunk below the floor
/// keeps drawing down to here.
pub fn drawable(cols: u16, rows: u16) -> bool {
    cols >= MIN_COLS && rows >= MIN_ROWS
}

/// The rail beside a tile that shows the native harness on a terminal
/// `cols` wide: the full rail where the tile still keeps
/// [`NATIVE_TILE_COLS`] beside it and the governance column, else no rail
/// (the tab strip lists the agents, one tile at a time).
pub fn rail_beside_native(cols: u16) -> Rail {
    rail_beside_native_with(cols, Widths::default())
}

/// [`rail_beside_native`] with the user's width preferences: a narrower
/// rail or column can make room for the rail, a wider one never takes
/// the tile's width (it gives way first, see [`resolve_widths`]).
pub fn rail_beside_native_with(cols: u16, widths: Widths) -> Rail {
    let widths = Widths {
        native: true,
        ..widths
    };
    let (rail, col) = resolve_widths(cols, widths, true);
    let column = col.map_or(0, |c| c + 1);
    let with_full = cols.saturating_sub(rail + 1 + column);
    if with_full >= NATIVE_TILE_COLS {
        Rail::Full
    } else {
        Rail::Hidden
    }
}

/// The slim rail beside a lone native-harness tile, from [`COLUMN_FROM`]
/// columns: one state glyph per agent, no cards.
pub const RAIL_WIDTH_SLIM: u16 = 3;

/// How much room the agents rail takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rail {
    /// The rail of cards, [`rail_width`] wide.
    #[default]
    Full,
    /// [`RAIL_WIDTH_SLIM`] wide: a glyph per agent.
    Slim,
    /// No rail and no separator: the workspace starts at the left edge.
    Hidden,
}

/// What the inspector card under the stages shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inspector {
    /// No inspector row at all: the governance column beside a tile
    /// carries the counts, so nothing is said twice.
    Hidden,
    /// One summary row (`i`).
    Collapsed,
    /// The GOVERNANCE tab.
    Governance,
    /// The WATCH tab, this many rows tall.
    Watch(u16),
}

/// What the layout is asked to make room for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutOpts {
    /// Panes to tile, 1 to [`MAX_PANES`].
    pub panes: usize,
    pub inspector: Inspector,
    /// A one-row tab strip over the panes (hidden while zoomed).
    pub strip: bool,
    /// The governance column on the right, where the terminal is wide
    /// enough (see [`column_width`]).
    pub column: bool,
    /// The rail's size.
    pub rail: Rail,
    /// The user's rail and column widths (none: the defaults).
    pub widths: Widths,
}

impl Default for LayoutOpts {
    fn default() -> LayoutOpts {
        LayoutOpts {
            panes: 1,
            inspector: Inspector::Governance,
            strip: false,
            column: false,
            rail: Rail::Full,
            widths: Widths::default(),
        }
    }
}

/// The regions of one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewLayout {
    pub header: Rect,
    pub rail: Rect,
    /// The one-column gutter between the rail and the stages.
    pub separator: Rect,
    /// The stage tab strip over the panes, when asked for.
    pub strip: Option<Rect>,
    /// The governance column on the right, full body height, when asked
    /// for and wide enough; one gutter column separates it from the panes.
    pub column: Option<Rect>,
    /// The tiled pane slots, gutter included.
    pub panes: Vec<Rect>,
    /// Each pane's stage: its slot inset by the gutter. The stage's border
    /// (or, when bare, its tab row) surrounds the PTY area.
    pub stages: Vec<Rect>,
    /// Narrow terminals: no gutter and no stage border, the tab row alone.
    pub bare: bool,
    /// The inspector card: tab row and body, or the one summary row.
    pub inspector: Option<Rect>,
    pub footer: Rect,
}

impl ViewLayout {
    /// True when the rail is in its compact form.
    pub fn rail_compact(&self) -> bool {
        self.rail.width <= RAIL_WIDTH_COMPACT
    }

    /// The terminal area of pane `i`: inside the stage border, or when
    /// bare between the tab row and the foot row (the folder and its git
    /// text, which the border's bottom edge carries otherwise).
    pub fn pane_inner(&self, i: usize) -> Option<Rect> {
        self.stages.get(i).map(|r| {
            if self.bare {
                Rect::new(r.x, r.y + 1, r.width, r.height.saturating_sub(2))
            } else {
                inner(*r)
            }
        })
    }

    /// True when the inspector is one row (collapsed, or squeezed).
    pub fn inspector_collapsed(&self) -> bool {
        self.inspector.is_some_and(|g| g.height == 1)
    }

    /// True when the governance tab has room for its sections only as one
    /// summary line.
    pub fn governance_narrow(&self) -> bool {
        self.header.width < GOVERNANCE_FULL_COLS
    }
}

/// `r` inset by `g` cells on every side.
pub fn inset(r: Rect, g: u16) -> Rect {
    Rect::new(
        r.x + g,
        r.y + g,
        r.width.saturating_sub(2 * g),
        r.height.saturating_sub(2 * g),
    )
}

/// `r` without its one-cell border.
pub fn inner(r: Rect) -> Rect {
    Rect::new(
        r.x + 1,
        r.y + 1,
        r.width.saturating_sub(2),
        r.height.saturating_sub(2),
    )
}

/// Splits `area` into the view's regions, or `None` when it is too small.
/// The inspector gives way first (the watch tab shrinks to the rows there
/// are, then the card drops to its summary row), so the panes always keep
/// [`MIN_PANE_ROWS`] rows each.
pub fn compute(area: Rect, opts: LayoutOpts) -> Option<ViewLayout> {
    if !drawable(area.width, area.height) {
        return None;
    }
    let (x, y, w, h) = (area.x, area.y, area.width, area.height);
    let body_y = y + 1;
    let body_h = h - 2;
    let strip_h = u16::from(opts.strip);
    let (full_w, col_w) = resolve_widths(w, opts.widths, opts.column);
    let (rail_w, sep_w) = match opts.rail {
        Rail::Full => (full_w, 1),
        Rail::Slim => (RAIL_WIDTH_SLIM, 1),
        Rail::Hidden => (0, 0),
    };
    let col_w = col_w.filter(|_| opts.column);
    let ws_x = x + rail_w + sep_w;
    let ws_w = w - rail_w - sep_w - col_w.map_or(0, |c| c + 1);
    let bare = w < GOVERNANCE_FULL_COLS;
    let gutter = if bare { 0 } else { STAGE_GUTTER };
    let panes_n = opts.panes.clamp(1, MAX_PANES);
    // Tiles stacked two high need room for two tiles of their minimum
    // height; the inspector gives way first.
    let stacked = panes_n > 2 || (panes_n == 2 && ws_w / 2 < MIN_TILE_COLS);
    let pane_rows_needed = if stacked {
        MIN_PANE_ROWS.max(2 * MIN_TILE_ROWS)
    } else {
        MIN_PANE_ROWS
    };
    let wanted = match opts.inspector {
        Inspector::Hidden => 0,
        Inspector::Collapsed => 1,
        Inspector::Governance if bare => 2,
        Inspector::Governance => GOVERNANCE_ROWS,
        Inspector::Watch(rows) => rows.max(WATCH_ROWS_MIN),
    };
    let room = body_h.saturating_sub(pane_rows_needed + strip_h);
    let insp_h = if wanted <= room {
        wanted
    } else if room >= 2 {
        room
    } else {
        1
    };
    let panes_h = body_h - insp_h - strip_h;
    let panes_area = Rect::new(ws_x, body_y + strip_h, ws_w, panes_h);
    let panes = tile(panes_area, panes_n);
    let stages: Vec<Rect> = panes.iter().map(|r| inset(*r, gutter)).collect();
    // The column's top border sits on the stage frames' top border row;
    // its bottom is the body's, so it runs beside an open inspector too
    // (the full body height when no stage has rows).
    let top = stages.iter().map(|s| s.y).min().unwrap_or(body_y);
    let body_end = body_y + body_h;
    let (col_y, col_h) = if body_end > top && stages.iter().any(|s| s.height > 0) {
        (top, body_end - top)
    } else {
        (body_y, body_h)
    };
    let inspector = (insp_h > 0).then(|| Rect::new(ws_x, body_y + strip_h + panes_h, ws_w, insp_h));
    Some(ViewLayout {
        header: Rect::new(x, y, w, 1),
        rail: Rect::new(x, body_y, rail_w, body_h),
        separator: Rect::new(x + rail_w, body_y, sep_w, body_h),
        strip: opts.strip.then(|| Rect::new(ws_x, body_y, ws_w, 1)),
        column: col_w.map(|c| Rect::new(x + w - c, col_y, c, col_h)),
        panes,
        stages,
        bare,
        inspector,
        footer: Rect::new(x, y + h - 1, w, 1),
    })
}

/// Tiles `n` panes in `area`: one fills it, two sit side by side (or
/// stack where side by side would be narrower than [`MIN_TILE_COLS`]),
/// three or four make a 2x2 grid: the third bottom-left, the fourth
/// bottom-right (three leave the bottom-right quarter empty).
pub fn tile(area: Rect, n: usize) -> Vec<Rect> {
    let n = n.clamp(1, MAX_PANES);
    let (x, y, w, h) = (area.x, area.y, area.width, area.height);
    let left_w = w / 2;
    let right_w = w - left_w;
    let top_h = h / 2;
    let bottom_h = h - top_h;
    match n {
        1 => vec![area],
        // Two panes sit side by side, unless that leaves each narrower
        // than an engine can draw in (OpenCode's runtime crashes below
        // about 30 columns): then they stack.
        2 if left_w < MIN_TILE_COLS.max(MIN_PANE_COLS) => vec![
            Rect::new(x, y, w, top_h),
            Rect::new(x, y + top_h, w, bottom_h),
        ],
        2 => vec![
            Rect::new(x, y, left_w, h),
            Rect::new(x + left_w, y, right_w, h),
        ],
        3 => vec![
            Rect::new(x, y, left_w, top_h),
            Rect::new(x + left_w, y, right_w, top_h),
            Rect::new(x, y + top_h, left_w, bottom_h),
        ],
        _ => vec![
            Rect::new(x, y, left_w, top_h),
            Rect::new(x + left_w, y, right_w, top_h),
            Rect::new(x, y + top_h, left_w, bottom_h),
            Rect::new(x + left_w, y + top_h, right_w, bottom_h),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(panes: usize, inspector: Inspector) -> LayoutOpts {
        LayoutOpts {
            panes,
            inspector,
            strip: false,
            column: false,
            rail: Rail::Full,
            widths: Widths::default(),
        }
    }

    #[test]
    fn the_column_runs_beside_an_open_watch_inspector_to_the_body_bottom() {
        for (w, h) in [(120u16, 40u16), (180, 45)] {
            for n in 1..=2 {
                let l = compute(
                    Rect::new(0, 0, w, h),
                    LayoutOpts {
                        column: true,
                        strip: true,
                        ..opts(n, Inspector::Watch(8))
                    },
                )
                .expect("fits");
                let col = l.column.expect("column");
                let insp = l.inspector.expect("inspector");
                assert_eq!(col.y, l.stages[0].y, "{w}x{h}");
                assert_eq!(col.bottom(), insp.bottom(), "{w}x{h}");
                assert_eq!(col.bottom(), l.rail.bottom(), "{w}x{h}");
            }
        }
    }

    #[test]
    fn the_column_spans_the_stage_frames_top_to_bottom() {
        for (w, h) in [(120u16, 40u16), (140, 40), (200, 50)] {
            for n in 1..=4 {
                for strip in [false, true] {
                    let l = compute(
                        Rect::new(0, 0, w, h),
                        LayoutOpts {
                            column: true,
                            strip,
                            ..opts(n, Inspector::Hidden)
                        },
                    )
                    .expect("fits");
                    let col = l.column.expect("column");
                    let top = l.stages.iter().map(|s| s.y).min().unwrap();
                    assert_eq!(
                        (col.y, col.bottom()),
                        (top, l.rail.bottom()),
                        "{w}x{h} n{n} {strip}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_slim_or_hidden_rail_gives_the_tile_the_width() {
        for (w, rail, x) in [
            (120u16, Rail::Slim, RAIL_WIDTH_SLIM + 1),
            (160, Rail::Slim, RAIL_WIDTH_SLIM + 1),
            (100, Rail::Hidden, 0),
            (80, Rail::Hidden, 0),
        ] {
            let l = compute(
                Rect::new(0, 0, w, 40),
                LayoutOpts {
                    rail,
                    column: true,
                    strip: true,
                    ..opts(1, Inspector::Collapsed)
                },
            )
            .expect("fits");
            assert_eq!(l.panes[0].x, x, "{w} {rail:?}");
            let right = l.column.map_or(w, |c| c.x - 1);
            assert_eq!(l.panes[0].right(), right, "{w}");
            assert_eq!(l.column.is_some(), w >= COLUMN_FROM, "{w}");
            if rail == Rail::Hidden {
                assert_eq!((l.rail.width, l.separator.width), (0, 0));
            }
        }
    }

    #[test]
    fn the_governance_column_sits_right_and_the_panes_shrink() {
        for (w, h, cw) in [(120u16, 40u16, COLUMN_WIDTH), (160, 50, COLUMN_WIDTH_WIDE)] {
            for n in 1..=4 {
                let l = compute(
                    Rect::new(0, 0, w, h),
                    LayoutOpts {
                        column: true,
                        strip: true,
                        ..opts(n, Inspector::Watch(8))
                    },
                )
                .expect("fits");
                let col = l.column.expect("column");
                assert_eq!((col.width, col.right()), (cw, w), "{w}x{h}");
                let top = l.stages.iter().map(|s| s.y).min().unwrap();
                assert_eq!((col.y, col.bottom()), (top, l.rail.bottom()), "{w}x{h}");
                let mut regions = vec![l.rail, col, l.inspector.unwrap(), l.strip.unwrap()];
                regions.extend(l.panes.iter().copied());
                for (i, a) in regions.iter().enumerate() {
                    for b in &regions[i + 1..] {
                        assert!(!overlaps(*a, *b), "{a:?} {b:?} at {w}x{h}");
                    }
                }
                for p in &l.panes {
                    assert!(p.right() < col.x, "a gutter before the column: {p:?}");
                    assert!(p.x > l.rail.right());
                }
                assert_eq!(
                    l.inspector.unwrap().right(),
                    col.x - 1,
                    "watch under the panes"
                );
                let pane_w: u16 = l
                    .panes
                    .iter()
                    .filter(|p| p.y == l.panes[0].y)
                    .map(|p| p.width)
                    .sum();
                assert_eq!(
                    pane_w,
                    w - rail_width(w) - 1 - cw - 1,
                    "{n} panes at {w}x{h}"
                );
            }
        }
        for (w, h) in [(100, 30), (80, 24), (119, 40)] {
            let l = compute(
                Rect::new(0, 0, w, h),
                LayoutOpts {
                    column: true,
                    ..LayoutOpts::default()
                },
            )
            .unwrap();
            assert!(l.column.is_none(), "no column at {w}x{h}");
            assert_eq!(l.panes[0].right(), w, "the panes take the width");
        }
        assert_eq!(column_width(139), Some(32));
        assert_eq!(column_width(140), Some(36));
    }

    #[test]
    fn the_tab_strip_takes_one_row_over_the_panes() {
        for (w, h) in [(120, 40), (80, 24)] {
            let area = Rect::new(0, 0, w, h);
            let l = compute(
                area,
                LayoutOpts {
                    strip: true,
                    ..opts(2, Inspector::Governance)
                },
            )
            .unwrap();
            let strip = l.strip.expect("strip");
            assert_eq!(strip.height, 1);
            assert_eq!(strip.y, 1);
            assert_eq!(strip.x, l.panes[0].x);
            assert_eq!(l.panes[0].y, 2, "panes start under it");
            assert!(l.panes[0].height >= MIN_PANE_ROWS / 2 * 2 / 2, "{w}x{h}");
            let insp = l.inspector.unwrap();
            assert_eq!(insp.bottom(), l.footer.y);
        }
        let l = compute(Rect::new(0, 0, 120, 40), opts(1, Inspector::Governance)).unwrap();
        assert!(l.strip.is_none());
        assert_eq!(l.panes[0].y, 1);
    }

    fn area_of(r: Rect) -> u32 {
        u32::from(r.width) * u32::from(r.height)
    }

    fn overlaps(a: Rect, b: Rect) -> bool {
        a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
    }

    #[test]
    fn at_120x40_the_regions_have_their_sizes() {
        let l = compute(Rect::new(0, 0, 120, 40), LayoutOpts::default()).expect("fits");
        assert_eq!(l.rail.width, RAIL_WIDTH);
        assert_eq!(l.rail.width, 32);
        assert!(!l.rail_compact());
        assert!(!l.bare);
        assert_eq!(l.header.height, 1);
        assert_eq!(l.footer.height, 1);
        assert_eq!(l.footer.y, 39);
        let insp = l.inspector.expect("inspector");
        assert_eq!(
            insp.height, GOVERNANCE_ROWS,
            "opens on Governance at 8 rows"
        );
        assert_eq!(l.panes.len(), 1);
        assert_eq!(l.panes[0].width, 120 - 33);
        assert_eq!(l.panes[0].height + insp.height, 38);
        assert_eq!(insp.y, l.panes[0].bottom());
        let collapsed = compute(Rect::new(0, 0, 120, 40), opts(1, Inspector::Collapsed)).unwrap();
        assert!(collapsed.inspector_collapsed());
        assert_eq!(collapsed.panes[0].height, 37);
    }

    #[test]
    fn stages_are_inset_by_the_gutter_and_bare_at_80_columns() {
        let l = compute(Rect::new(0, 0, 120, 40), opts(2, Inspector::Governance)).unwrap();
        for (slot, stage) in l.panes.iter().zip(&l.stages) {
            assert_eq!(stage.x, slot.x + 1);
            assert_eq!(stage.y, slot.y + 1);
            assert_eq!(stage.width, slot.width - 2);
            assert_eq!(stage.height, slot.height - 2);
        }
        let inner = l.pane_inner(0).unwrap();
        assert_eq!(
            inner,
            Rect::new(
                l.stages[0].x + 1,
                l.stages[0].y + 1,
                l.stages[0].width - 2,
                l.stages[0].height - 2
            )
        );
        // One blank row between the stages and the inspector.
        assert_eq!(l.inspector.unwrap().y, l.stages[0].bottom() + 1);

        let l = compute(Rect::new(0, 0, 80, 24), LayoutOpts::default()).unwrap();
        assert!(l.bare);
        assert_eq!(l.stages[0], l.panes[0], "no gutter at 80 columns");
        let inner = l.pane_inner(0).unwrap();
        assert_eq!(inner.y, l.stages[0].y + 1, "the tab row stays");
        assert_eq!(inner.width, l.stages[0].width, "no border");
        assert_eq!(
            inner.bottom() + 1,
            l.stages[0].bottom(),
            "one foot row under the terminal"
        );
    }

    #[test]
    fn panes_tile_without_overlap_and_fill_the_workspace() {
        for (w, h) in [(120, 40), (160, 50)] {
            for n in 1..=4 {
                let l = compute(Rect::new(0, 0, w, h), opts(n, Inspector::Watch(8))).expect("fits");
                assert_eq!(l.panes.len(), n);
                let ws_w = u32::from(w - rail_width(w) - 1);
                let ws_h = u32::from(l.inspector.unwrap().y - 1);
                let total: u32 = l.panes.iter().map(|r| area_of(*r)).sum();
                // Three tiles leave the bottom-right quarter of the grid.
                let empty = if n == 3 {
                    area_of(Rect::new(0, 0, l.panes[1].width, l.panes[2].height))
                } else {
                    0
                };
                assert_eq!(total + empty, ws_w * ws_h, "{n} panes at {w}x{h}");
                for i in 0..n {
                    for j in 0..n {
                        if i != j {
                            assert!(!overlaps(l.panes[i], l.panes[j]), "{i} {j} at {w}x{h}");
                        }
                    }
                    let inner = l.pane_inner(i).unwrap();
                    assert!(inner.width >= 20 && inner.height >= 3, "{inner:?}");
                }
            }
        }
    }

    #[test]
    fn two_panes_sit_side_by_side_and_three_or_four_make_a_grid() {
        let l = compute(Rect::new(0, 0, 120, 40), opts(2, Inspector::Collapsed)).unwrap();
        assert_eq!(l.panes[0].y, l.panes[1].y);
        assert_eq!(l.panes[0].height, 37);
        // Three: the third bottom-left, under the first, as wide as it.
        let l = compute(Rect::new(0, 0, 120, 40), opts(3, Inspector::Collapsed)).unwrap();
        assert_eq!(l.panes[2].x, l.panes[0].x);
        assert_eq!(l.panes[2].width, l.panes[0].width);
        assert_eq!(l.panes[2].y, l.panes[0].bottom());
        // Four: the fourth bottom-right.
        let l = compute(Rect::new(0, 0, 120, 40), opts(4, Inspector::Collapsed)).unwrap();
        assert_eq!(l.panes[3].x, l.panes[1].x);
        assert_eq!(l.panes[3].y, l.panes[1].bottom());
        for r in &l.panes {
            assert!(
                r.width >= MIN_TILE_COLS && r.height >= MIN_TILE_ROWS,
                "{r:?}"
            );
        }
    }

    #[test]
    fn stacked_tiles_keep_ten_rows_at_80x24() {
        let l = compute(Rect::new(0, 0, 80, 24), opts(2, Inspector::Watch(8))).unwrap();
        assert_eq!(l.panes[0].x, l.panes[1].x, "stacked at 80 columns");
        for r in &l.panes {
            assert!(r.height >= MIN_TILE_ROWS, "{r:?}");
        }
    }

    #[test]
    fn at_80x24_everything_fits() {
        let area = Rect::new(0, 0, 80, 24);
        for insp in [
            Inspector::Governance,
            Inspector::Watch(WATCH_ROWS_MIN),
            Inspector::Watch(16),
        ] {
            let l = compute(area, opts(1, insp)).expect("fits");
            let mut regions = vec![l.header, l.rail, l.separator, l.footer];
            regions.extend(l.panes.iter().copied());
            regions.extend(l.inspector);
            for r in regions {
                assert!(
                    r.right() <= area.right() && r.bottom() <= area.bottom(),
                    "{r:?}"
                );
                assert!(r.width > 0 && r.height > 0, "{r:?}");
            }
            assert!(l.panes[0].height >= MIN_PANE_ROWS);
        }
        let l = compute(area, LayoutOpts::default()).unwrap();
        assert!(l.rail_compact());
        assert_eq!(l.rail.width, 20);
        assert_eq!(
            l.inspector.unwrap().height,
            2,
            "narrow governance is one line"
        );
        let small = compute(area, opts(1, Inspector::Watch(WATCH_ROWS_MIN))).unwrap();
        assert_eq!(
            small.inspector.unwrap().height,
            3,
            "a watch survives at 80x24"
        );
    }

    #[test]
    fn two_panes_stack_when_side_by_side_would_be_too_narrow() {
        let l = compute(Rect::new(0, 0, 80, 24), opts(2, Inspector::Governance)).unwrap();
        assert_eq!(l.panes[0].x, l.panes[1].x, "stacked at 80 columns");
        assert!(l.panes[0].width >= 50);
        assert!(l.pane_inner(1).unwrap().height >= 5);
        let l = compute(Rect::new(0, 0, 120, 40), opts(2, Inspector::Governance)).unwrap();
        assert_eq!(l.panes[0].y, l.panes[1].y, "side by side at 120");
    }

    #[test]
    fn rail_widens_with_the_terminal() {
        assert_eq!(rail_width(80), 20);
        assert_eq!(rail_width(99), 20);
        assert_eq!(rail_width(100), 32);
        assert_eq!(rail_width(139), 32);
        assert_eq!(rail_width(140), 40);
        let l = compute(Rect::new(0, 0, 160, 50), LayoutOpts::default()).unwrap();
        assert_eq!(l.rail.width, 40);
    }

    #[test]
    fn panes_keep_fourteen_rows_at_120x40_with_the_tall_watch() {
        let l = compute(Rect::new(0, 0, 120, 40), opts(1, Inspector::Watch(16))).unwrap();
        assert!(l.panes[0].height >= 14, "{:?}", l.panes[0]);
        assert_eq!(l.inspector.unwrap().height, 16);
        let l = compute(Rect::new(0, 0, 120, 30), opts(1, Inspector::Watch(16))).unwrap();
        assert!(l.panes[0].height >= 14);
        assert_eq!(
            l.inspector.unwrap().height,
            14,
            "the watch grows only to the rows it has"
        );
        let l = compute(Rect::new(0, 0, 120, 24), opts(4, Inspector::Watch(16))).unwrap();
        assert!(l.panes[0].height >= 7);
        assert!(l.inspector.unwrap().height >= 1);
    }

    #[test]
    fn below_80x24_does_not_fit() {
        assert!(compute(Rect::new(0, 0, 79, 24), LayoutOpts::default()).is_none());
        assert!(compute(Rect::new(0, 0, 80, 23), LayoutOpts::default()).is_none());
        assert!(!drawable(79, 40));
        assert!(drawable(80, 24));
    }

    #[test]
    fn the_view_opens_from_its_floor_and_draws_down_to_80x24() {
        assert_eq!((FLOOR_COLS, FLOOR_ROWS), (120, 30));
        assert!(fits(120, 30) && fits(200, 60));
        assert!(!fits(119, 30) && !fits(120, 29) && !fits(100, 30) && !fits(80, 24));
        // Open already, the layout still computes down to 80x24.
        assert!(drawable(80, 24) && !drawable(80, 23));
        assert!(compute(Rect::new(0, 0, 100, 30), LayoutOpts::default()).is_some());
    }

    #[test]
    fn a_native_tile_keeps_its_width_and_the_rail_makes_way() {
        // At the floor the tile alone takes 87 columns: 83 inside.
        let l = compute(
            Rect::new(0, 0, FLOOR_COLS, FLOOR_ROWS),
            LayoutOpts {
                strip: true,
                column: true,
                rail: rail_beside_native(FLOOR_COLS),
                inspector: Inspector::Hidden,
                ..LayoutOpts::default()
            },
        )
        .unwrap();
        assert_eq!(l.panes[0].width, 87);
        assert!(l.panes[0].width >= NATIVE_TILE_COLS);
        assert_eq!(l.pane_inner(0).unwrap().width, 83);
        assert!(l.inspector.is_none(), "no row under the tile");
        assert_eq!(l.panes[0].height, FLOOR_ROWS - 3);
        assert_eq!(l.panes[0].height, NATIVE_TILE_ROWS);
        // The full rail would leave the tile 54 columns at 120, 62 at
        // 140, 82 at 160: hidden; from 162 it comes back.
        for w in [100u16, 120, 140, 160] {
            assert_eq!(rail_beside_native(w), Rail::Hidden, "{w}");
        }
        assert_eq!(rail_beside_native(162), Rail::Full);
        let l = compute(
            Rect::new(0, 0, 162, 40),
            LayoutOpts {
                strip: true,
                column: true,
                rail: Rail::Full,
                inspector: Inspector::Hidden,
                ..LayoutOpts::default()
            },
        )
        .unwrap();
        assert!(l.panes[0].width >= NATIVE_TILE_COLS, "{:?}", l.panes[0]);
    }
    fn prefs(rail: u16, column: u16) -> Widths {
        Widths {
            rail: Some(rail),
            column: Some(column),
            native: false,
        }
    }

    #[test]
    fn no_preference_is_the_default_widths_at_every_size() {
        for w in [80u16, 99, 100, 119, 120, 139, 140, 160, 180, 240] {
            for column in [false, true] {
                assert_eq!(
                    resolve_widths(w, Widths::default(), column),
                    (rail_width(w), column_width(w)),
                    "{w}"
                );
                let native = Widths {
                    native: true,
                    ..Widths::default()
                };
                assert_eq!(
                    resolve_widths(w, native, column),
                    (rail_width(w), column_width(w))
                );
            }
            assert_eq!(
                rail_beside_native_with(w, Widths::default()),
                rail_beside_native(w)
            );
        }
    }

    #[test]
    fn width_preferences_clamp_to_their_ranges() {
        assert_eq!(
            (clamp_rail(0), clamp_rail(99)),
            (RAIL_PREF_MIN, RAIL_PREF_MAX)
        );
        assert_eq!(
            (clamp_column(1), clamp_column(200)),
            (COLUMN_PREF_MIN, COLUMN_PREF_MAX)
        );
        assert_eq!(resolve_widths(200, prefs(2, 3), true), (16, Some(24)));
        assert_eq!(resolve_widths(240, prefs(90, 90), true), (60, Some(60)));
        // Below the compact threshold and the column's floor the
        // terminal's defaults apply as today.
        assert_eq!(
            resolve_widths(90, prefs(50, 50), true),
            (RAIL_WIDTH_COMPACT, None)
        );
        assert_eq!(resolve_widths(110, prefs(24, 50), true), (24, None));
    }

    #[test]
    fn a_preference_that_cannot_fit_gives_way_column_first() {
        // 60 + 60 leave the panes 58 at 180: kept.
        assert_eq!(resolve_widths(180, prefs(60, 60), true), (60, Some(60)));
        // At 120 they would leave none: the column gives way to its
        // smallest, then the rail as far as the panes need.
        let (rail, col) = resolve_widths(120, prefs(60, 60), true);
        assert_eq!((rail, col), (40, Some(24)));
        assert_eq!(120 - (rail + 1) - (col.unwrap() + 1), PREF_PANES_MIN);
        // The column off: only the rail counts.
        assert_eq!(resolve_widths(120, prefs(60, 60), false), (60, Some(60)));
        // Every width from the floor: the panes keep their minimum and the
        // layout always computes.
        for w in COLUMN_FROM..=240 {
            for (r, c) in [(60, 60), (16, 24), (40, 50), (24, 48)] {
                let (rail, col) = resolve_widths(w, prefs(r, c), true);
                let panes = w - (rail + 1) - col.map_or(0, |c| c + 1);
                assert!(panes >= PREF_PANES_MIN, "{w}: {r}/{c} -> {rail}/{col:?}");
                let l = compute(
                    Rect::new(0, 0, w, FLOOR_ROWS),
                    LayoutOpts {
                        column: true,
                        widths: prefs(r, c),
                        ..LayoutOpts::default()
                    },
                )
                .expect("fits");
                assert_eq!(l.rail.width, rail);
                assert_eq!(l.column.map(|c| c.width), col);
            }
        }
    }

    #[test]
    fn beside_a_native_tile_a_preference_never_takes_the_tiles_width() {
        let native = |r, c| Widths {
            native: true,
            ..prefs(r, c)
        };
        // Wide prefs at 180 shrink until the tile keeps 84.
        let (rail, col) = resolve_widths(180, native(60, 60), true);
        assert_eq!(180 - (rail + 1) - (col.unwrap() + 1), NATIVE_TILE_COLS);
        assert_eq!(rail_beside_native_with(180, native(60, 60)), Rail::Full);
        // Narrow prefs bring the rail back where the defaults hide it.
        assert_eq!(rail_beside_native(140), Rail::Hidden);
        assert_eq!(rail_beside_native_with(140, native(16, 24)), Rail::Full);
        assert_eq!(rail_beside_native_with(120, native(16, 24)), Rail::Hidden);
    }
}
