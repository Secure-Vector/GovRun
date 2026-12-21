//! The harness full screen, the default `govrun` screen: a header bar,
//! the transcript (the welcome block on a fresh session), the approval
//! strip when an ask is pending, the governance status line, the input
//! box and a four-hint footer. `g` opens the governance drawer, `?` the
//! keys overlay, `/model` the model picker.
//!
//! Every region keeps two empty columns on the left and right; only the
//! input box and the drawer have borders.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::pane::{
    ACCENT, BG_CARD, BORDER, DANGER, Item, MUTED, Pal, PaneState, SECONDARY, SUCCESS, Sec, Stop,
    TEXT, WARNING, context_band, context_pct_of, fit,
};

/// Empty columns on each side of every region.
pub const GUTTER: u16 = 2;
/// The input box's height, borders included.
pub const INPUT_ROWS: u16 = 3;
/// From this width the drawer takes the right third; narrower, it covers
/// the transcript.
pub const DRAWER_SIDE_COLS: u16 = 100;
/// The agents strip gives way when the transcript would keep fewer rows.
pub const STRIP_MIN_TRANSCRIPT: u16 = 3;
/// The welcome face's height: antennae, head top, eyes, head bottom.
pub const MASCOT_MIN_ROWS: u16 = 4;
/// From this many rows (and [`MASCOT_BLOCK_MIN_COLS`] columns) the top of
/// the harness is the mascot block for the whole session: the face's
/// [`MASCOT_MIN_ROWS`] rows beside the wordmark, the claim, the session
/// line and the hint. Smaller, the one-row header as before.
pub const MASCOT_BLOCK_MIN_ROWS: u16 = 30;
/// The mascot block's narrowest terminal.
pub const MASCOT_BLOCK_MIN_COLS: u16 = 80;
/// The footer's hints, all of them.
/// (`g governance` is in the palette and `?`.)
pub const FOOTER_HINTS: [(&str, &str); 3] = [("Enter", "send"), ("/", "commands"), ("?", "keys")];
/// The footer's hints while an ask waits on an empty input.
pub const ASK_HINTS: [(&str, &str); 3] = [("y", "allow"), ("n", "deny"), ("?", "keys")];
/// The footer's hints while the drawer has the keys (`←/→` still turns;
/// `?` says so).
pub const DRAWER_HINTS: [(&str, &str); 4] = [
    ("↑/↓", "move"),
    ("Enter", "open"),
    ("Tab", "back"),
    ("g", "close"),
];
/// The footer's hints while the drawer is open and the input has the
/// keys.
pub const PINNED_HINTS: [(&str, &str); 3] = [("Enter", "send"), ("Tab", "drawer"), ("g", "close")];
/// The same while an ask waits on an empty input.
pub const PINNED_ASK_HINTS: [(&str, &str); 3] = [("y", "allow"), ("n", "deny"), ("g", "close")];
/// The ask row: `s` and `p` too when the ask can be remembered; the
/// pinned drawer ends on `g close` instead of `? keys`.
pub fn ask_hints(s: &PaneState) -> Vec<(&'static str, &'static str)> {
    let offered = s
        .ask
        .as_ref()
        .and_then(|a| s.remember.get(&a.ask_id))
        .is_some_and(crate::remember::offers);
    let mut v = vec![("y", "allow"), ("n", "deny")];
    if offered {
        v.push(("s", "this session"));
        v.push(("p", "add rule"));
    }
    v.push(if s.drawer {
        ("g", "close")
    } else {
        ("?", "keys")
    });
    v
}
/// Three spaces between footer hints.
const HINT_GAP: &str = "   ";
/// The welcome's what-to-do line, whole parts dropped from the end by
/// width (`? keys` is the footer's, so it is not repeated here).
pub const WELCOME_HINTS: [&str; 2] = ["type a task and press Enter", "g shows every call governed"];

/// Hosted only: the welcome's line under the hints saying what this is.
pub use govrun_tui::brand::HOSTED_WELCOME;
/// [`HOSTED_WELCOME`] when the full line does not fit.
pub use govrun_tui::brand::HOSTED_WELCOME_MID;
/// [`HOSTED_WELCOME`] under 70 columns.
pub const HOSTED_WELCOME_SHORT: &str = "n runs other engines beside it";

/// The hosted welcome line for a screen `cols` wide with `room` columns
/// for text.
pub fn hosted_welcome(cols: usize, room: usize) -> &'static str {
    if cols < 70 {
        HOSTED_WELCOME_SHORT
    } else if HOSTED_WELCOME.width() <= room {
        HOSTED_WELCOME
    } else if HOSTED_WELCOME_MID.width() <= room {
        HOSTED_WELCOME_MID
    } else {
        HOSTED_WELCOME_SHORT
    }
}

/// The word the status line and the drawer's header show, in the
/// secondary grey (a mode, not a state), while auto-approve is on.
pub const AUTO_APPROVE_WORD: &str = "auto-approve";
/// The welcome's line naming the gate's mode and how to change it.
/// Each also points at `/permissions`, and fits the welcome's text column
/// at 80 columns. None while auto-approve is on: the session's first line
/// says it once, with what still asks.
pub fn mode_welcome(enforced: bool, auto: bool) -> Option<&'static str> {
    match (enforced, auto) {
        (_, true) => None,
        (true, false) => Some("enforce · asks wait for you · /permissions per tool"),
        (false, false) => Some("observe · tools run without asking · /permissions per tool"),
    }
}

/// The small Guardian's strip: five cells.
pub const FACE_COLS: usize = 5;

/// The status line's name from 100 columns.
pub use govrun_tui::brand::STATUS_BRAND;
/// The status line's name from 80 to 99 columns.
pub use govrun_tui::brand::STATUS_BRAND_SHORT;

/// The most the status line's name may take at `cols` columns: the whole
/// name from 100, the short one from 80, none below (the hints never
/// give way to it).
pub fn status_brand(cols: usize) -> &'static str {
    if cols < 80 {
        ""
    } else if cols < 100 {
        STATUS_BRAND_SHORT
    } else {
        STATUS_BRAND
    }
}
/// The one-time note under the welcome while no app is connected.
pub use govrun_tui::brand::detection_off_note;
/// Hints any footer shows, at most.
pub const MAX_HINTS: usize = 4;
/// The newline key: Shift-Enter where the terminal tells it apart from
/// Enter (keyboard enhancement on), else Alt-Enter.
pub fn newline_key(shift_enter: bool) -> &'static str {
    if shift_enter {
        "Shift-Enter"
    } else {
        "Alt-Enter"
    }
}

/// The keys overlay's rows: the six that matter first ([`KEYS_FIRST`];
/// in a tile `Ctrl-G agents` takes the place of `? keys`), then the rest
/// ([`KEYS`], the newline key as the terminal reports it).
pub fn keys_rows(shift_enter: bool, hosted: bool) -> Vec<(&'static str, &'static str)> {
    let mut k = KEYS_FIRST.to_vec();
    if hosted {
        k[4] = ("Ctrl-G", "agents");
    }
    let mut rest = KEYS.to_vec();
    rest[0].0 = newline_key(shift_enter);
    k.extend(rest);
    k
}

/// The six keys `?` lists first.
pub const KEYS_FIRST: [(&str, &str); 6] = [
    ("Enter", "send"),
    ("Esc", "clear the input, close"),
    ("g", "governance"),
    ("/", "commands"),
    ("?", "this list"),
    ("Ctrl-C", "stop the turn (twice: quit)"),
];

/// A keys overlay text wraps past this many columns.
const KEYS_TEXT_MAX: usize = 48;

/// The rest of the keys, after [`KEYS_FIRST`] (with enhancement on).
pub const KEYS: [(&str, &str); 13] = [
    ("Shift-Enter", "newline (or Ctrl-J)"),
    ("↑/↓", "earlier input"),
    ("@", "file picker"),
    ("←/→", "turns in the drawer, groups in the pickers"),
    (
        "Tab, Shift-Tab",
        "next or previous tool row, or into the open drawer",
    ),
    ("Tab, Shift-Tab", "next or previous command suggestion"),
    ("PgUp/PgDn", "scroll the transcript"),
    ("drag, y", "copy a selection, or the selected message"),
    ("/transcript", "the model's words only, or every tool row"),
    ("/lessons", "what past sessions taught"),
    ("/decide model", "pick the decision model beside the LLM"),
    ("/decide", crate::slash::DECIDE_LINE),
    ("/quit", "end the session"),
];

/// The header's app state when no app answered.
pub const STANDALONE: &str = "standalone · no app";

/// Text on a filled state colour (the ask strip's choice).
const PILL_FG: Color = crate::pane::ON_STATE;

/// Where the full screen puts each region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Regions {
    pub header: Rect,
    pub transcript: Rect,
    pub ask: Option<Rect>,
    pub status: Rect,
    pub input: Rect,
    /// The agents strip, one row under the input box, while this session
    /// has a team.
    pub strip: Option<Rect>,
    pub footer: Rect,
}

/// The regions of a full screen `area` (at least the pane's minimum).
pub fn regions(area: Rect, ask: bool) -> Regions {
    regions_with(area, ask, 1)
}

/// [`regions`] with a footer `footer` rows tall (its hints wrap under the
/// model line when both do not fit on one; the blank row over it goes).
pub fn regions_with(area: Rect, ask: bool, footer: u16) -> Regions {
    regions_for(area, ask, footer, true)
}

/// [`regions_with`] with or without the header bar: hosted, the view's
/// header and the tile's title carry the name, so the pane draws none and
/// the transcript starts on the first row (`header` is zero rows tall).
pub fn regions_for(area: Rect, ask: bool, footer: u16, header: bool) -> Regions {
    regions_strip(area, ask, footer, header, false)
}

/// [`regions_for`] with the agents strip (`strip`): one row between the
/// input box and the footer's blank row; the input box and everything
/// over it move up one row.
pub fn regions_strip(area: Rect, ask: bool, footer: u16, header: bool, strip: bool) -> Regions {
    let x = area.x + GUTTER;
    let w = area.width.saturating_sub(2 * GUTTER);
    let bottom = area.bottom();
    let rows = footer;
    let footer = Rect::new(x, bottom.saturating_sub(rows), w, rows);
    // One blank row between the input box and a one-row footer; a
    // wrapped footer takes it, so the transcript keeps its rows.
    let gap = u16::from(rows < 2);
    let strip_rows = u16::from(strip);
    // Saturating: a screen too short for every region squeezes the top
    // ones to nothing instead of wrapping round.
    let input = Rect::new(
        x,
        footer.y.saturating_sub(gap + strip_rows + INPUT_ROWS),
        w,
        INPUT_ROWS,
    );
    let strip = strip.then(|| Rect::new(x, input.bottom(), w, 1));
    // No row over the input but the transcript's own wait line: `status`
    // is a zero-height marker at the input's top edge (what the overlays
    // and the drawer stop above).
    let status = Rect::new(x, input.y, w, 0);
    // The ask: its line, then `allow` and `deny` as a two-row list.
    let ask = ask.then(|| Rect::new(x, status.y.saturating_sub(4), w, 3));
    // One blank row under the header bar.
    let top = if header { area.y + 2 } else { area.y };
    let end = ask.map_or(status.y.saturating_sub(1), |a| a.y);
    Regions {
        header: Rect::new(area.x, area.y, area.width, u16::from(header)),
        transcript: Rect::new(x, top, w, end.saturating_sub(top)),
        ask,
        status,
        input,
        strip,
        footer,
    }
}

/// `r` with the drawer open (`drawer`): from [`DRAWER_SIDE_COLS`] the
/// drawer sits beside the transcript, so the transcript narrows by the
/// drawer's width and one gutter and wraps there; under it the drawer
/// covers the transcript whole and nothing changes. The input and the
/// footer keep the full width.
pub fn beside_drawer(area: Rect, mut r: Regions, drawer: bool) -> Regions {
    if drawer && area.width >= DRAWER_SIDE_COLS {
        let cut = area.width / 3 + GUTTER;
        r.transcript.width = r.transcript.width.saturating_sub(cut);
    }
    r
}

fn zone(s: &PaneState) -> &'static str {
    if s.info.enforced {
        govrun_tui::MODE_ENFORCED
    } else {
        govrun_tui::MODE_OBSERVED
    }
}

/// The header's mode while auto-approve is on, where it fits (it does at
/// 80 columns): what it does, and the way back.
pub const AUTO_APPROVE_HEADER: &str = "auto-approve on · floor still asks · /manual";

/// The session's first line when auto-approve is on by default.
pub const AUTO_DEFAULT_LINE: &str = "auto-approve on · rm -rf, deletes outside the workspace, sudo, publish and force push still ask · /manual answers every ask yourself";

/// The session's first line under `--manual`.
pub const MANUAL_LINE: &str = "auto-approve off · asks wait for your answer · /auto on";

/// The mode as a word (no filled pill): `enforced` or `observed` in the
/// secondary tone; while auto-approve is on, [`AUTO_APPROVE_HEADER`]
/// (`long`) or [`AUTO_APPROVE_WORD`] in the secondary tone, as the status
/// line says it.
fn zone_word(s: &PaneState, long: bool, p: Pal) -> Span<'static> {
    match (s.auto_approve, long) {
        (true, true) => Span::styled(AUTO_APPROVE_HEADER, p.fg(SECONDARY)),
        (true, false) => Span::styled(AUTO_APPROVE_WORD, p.fg(SECONDARY)),
        (false, _) => Span::styled(zone(s), p.fg(SECONDARY)),
    }
}

fn width_of(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.width()).sum()
}

/// The welcome head's idle frame at `tick`: 1 on the blink tick (one in
/// [`govrun_mascot::BLINK_EVERY`]), else 0. No startup sweep.
pub(crate) fn header_face_frame(tick: u32) -> u8 {
    let every = govrun_mascot::BLINK_EVERY;
    u8::from(tick % every == every - 1)
}

/// What the head's eye row shows: a state and the tick it is drawn at.
pub(crate) type HeadFace = (govrun_mascot::WardenState, u32);

/// The head at rest, eyes open.
pub(crate) const REST: HeadFace = (govrun_mascot::WardenState::Idle, 0);

/// The idle head for a [`header_face_frame`]: open, or the blink.
pub(crate) fn idle_face(frame: u8) -> HeadFace {
    let tick = if frame == 1 {
        govrun_mascot::BLINK_EVERY - 1
    } else {
        0
    };
    (govrun_mascot::WardenState::Idle, tick)
}

/// True when the welcome face draws its ASCII surface: no colour
/// (`NO_COLOR`) or an ASCII terminal. The context bar follows the same
/// switch, so the two change together.
fn face_ascii(p: Pal) -> bool {
    !p.0 || govrun_tui::waiting::ascii_terminal()
}

/// Row `i` of the 4-row head: antennae, shell top, the eye row (the
/// Warden's face for `face` on the visor), shell bottom. The shell is
/// grey; the visor carries the state's colour.
fn compact_welcome_face_row(i: usize, face: HeadFace, p: Pal) -> Line<'static> {
    let (state, tick) = face;
    let [l, m, r] = govrun_mascot::face(state, tick, face_ascii(p));
    if face_ascii(p) {
        return Line::raw(match i {
            0 => "  o\\     /o  ".to_string(),
            1 => "   .-----.   ".to_string(),
            2 => format!("  | {l} {m} {r} |  "),
            _ => "   '-----'   ".to_string(),
        });
    }
    let light = govrun_tui::theme::light();
    let rgb = govrun_tui::theme::rgb_colour;
    let body = Style::default().fg(rgb(govrun_tui::theme::guardian_shell_rgb(light)));
    match i {
        0 => Line::from(Span::styled("  •╲     ╱•  ", body)),
        1 => Line::from(Span::styled("   ▄█████▄   ", body)),
        2 => {
            let eyes = Style::default()
                .fg(rgb(govrun_tui::theme::guardian_eyes_rgb(
                    state, tick, light,
                )))
                .bg(rgb(govrun_tui::theme::guardian_visor_rgb(state, light)));
            Line::from(vec![
                Span::raw("  "),
                Span::styled("█", body),
                Span::styled(format!(" {l} {m} {r} "), eyes),
                Span::styled("█", body),
                Span::raw("  "),
            ])
        }
        _ => Line::from(Span::styled("   ▀█████▀   ", body)),
    }
}

/// The header bar: `◆ GovRun 0.1.0 · harness by SecureVector` on the left
/// and, on the right only when something needs attention, `1 waiting` in
/// the ask colour. No model and no mode: they live on the row under the
/// input. The `◆` is the screen's one accent. Narrow, the byline shortens
/// (`by SecureVector`), then goes, then the version.
pub(crate) fn header_spans(
    s: &PaneState,
    width: usize,
    p: Pal,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let left = |version: bool, byline: u8| {
        let mut v = vec![Span::styled(govrun_tui::glyph("◆ ", "* "), p.fg(ACCENT))];
        v.push(Span::styled(govrun_tui::PRODUCT, p.bold(TEXT)));
        if version && !s.info.version.is_empty() {
            v.push(Span::styled(
                format!(" {}", govrun_tui::sanitize(&s.info.version)),
                p.fg(SECONDARY),
            ));
        }
        v.extend(byline_spans(byline, p));
        v
    };
    let waiting = s.asks_open();
    let right = if waiting > 0 {
        vec![Span::styled(format!("{waiting} waiting"), p.fg(WARNING))]
    } else {
        Vec::new()
    };
    let gap = if right.is_empty() { 0 } else { 2 };
    // The byline shrinks before it goes: `harness by SecureVector`, then
    // `by SecureVector`, then none; the version goes last.
    for (version, byline) in [(true, 2), (true, 1), (true, 0), (false, 0)] {
        let l = left(version, byline);
        if width_of(&l) + gap + width_of(&right) <= width {
            return (l, right);
        }
    }
    (left(false, 0), right)
}

/// ` · harness by SecureVector` (2), ` · by SecureVector` (1) or nothing:
/// the dots and the lead muted, the company in the accent.
fn byline_spans(byline: u8, p: Pal) -> Vec<Span<'static>> {
    match byline {
        1 => vec![
            Span::styled(" · by ", p.fg(MUTED)),
            Span::styled(govrun_tui::COMPANY, p.fg(ACCENT)),
        ],
        2 => {
            let (lead, name) = govrun_tui::BYLINE
                .split_once(govrun_tui::COMPANY)
                .map_or((govrun_tui::BYLINE, ""), |(l, _)| (l, govrun_tui::COMPANY));
            vec![
                Span::styled(" · ", p.fg(MUTED)),
                Span::styled(lead, p.fg(MUTED)),
                Span::styled(name, p.fg(ACCENT)),
            ]
        }
        _ => Vec::new(),
    }
}

/// Between facts on the row under the input.
const FACT_SEP: &str = " · ";

/// What the row under the input shows, widest first: the brand words, the
/// mode, the context and the spend. Narrow, the folder gives way before
/// the facts: the brand goes first, then the folder shortens (the branch
/// stays), then the branch goes, and only then the spend, the context and
/// the mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Level {
    pub model: bool,
    pub brand: bool,
    pub mode: bool,
    pub ctx: bool,
    /// The context as the bar (`context ▰▱▱▱▱▱▱▱▱▱ 8% of 200k`), else
    /// the share alone (`context 8%`): the bar goes before the percentage.
    pub bar: bool,
    pub spend: bool,
    /// The folder and branch after the face: 2 the folder (at most
    /// [`crate::place::CWD_MAX`] cells) and the branch, 3 the folder
    /// shortened and the branch, 1 the folder alone, 0 the folder
    /// shortened further and no branch, 4 no folder (the context bar is
    /// kept instead).
    pub place: u8,
}

/// The levels, widest first (the model itself is the last to go): the
/// brand goes, then the folder shortens and the branch stays, then the
/// branch goes, and only then the spend, the context, the mode and
/// the model.
const LEVELS: [Level; 8] = [
    Level {
        model: true,
        brand: true,
        mode: true,
        ctx: true,
        bar: true,
        spend: true,
        place: 2,
    },
    Level {
        model: true,
        brand: false,
        mode: true,
        ctx: true,
        bar: true,
        spend: true,
        place: 2,
    },
    Level {
        model: true,
        brand: false,
        mode: true,
        ctx: true,
        bar: false,
        spend: true,
        place: 3,
    },
    Level {
        model: true,
        brand: false,
        mode: true,
        ctx: true,
        bar: false,
        spend: true,
        place: 0,
    },
    Level {
        model: true,
        brand: false,
        mode: true,
        ctx: true,
        bar: false,
        spend: false,
        place: 0,
    },
    Level {
        model: true,
        brand: false,
        mode: true,
        ctx: false,
        bar: false,
        spend: false,
        place: 0,
    },
    Level {
        model: true,
        brand: false,
        mode: false,
        ctx: false,
        bar: false,
        spend: false,
        place: 0,
    },
    Level {
        model: false,
        brand: false,
        mode: false,
        ctx: false,
        bar: false,
        spend: false,
        place: 0,
    },
];

/// The ladder the footer walks: [`LEVELS`] with, after the second step,
/// the bar kept while the folder shortens and the branch goes (the
/// context bar sits under the typing space), and only
/// then the bar-less form of the second step.
fn ladder() -> Vec<Level> {
    let mut v = LEVELS.to_vec();
    v.insert(
        2,
        Level {
            place: 3,
            ..LEVELS[1]
        },
    );
    v.insert(
        3,
        Level {
            place: 0,
            ..LEVELS[1]
        },
    );
    v.insert(
        4,
        Level {
            place: 4,
            ..LEVELS[1]
        },
    );
    v.insert(
        5,
        Level {
            bar: false,
            ..LEVELS[1]
        },
    );
    v
}

/// The model alone: `claude-sonnet-5`.
fn model_only(s: &PaneState) -> String {
    let m = if s.totals.model.trim().is_empty() {
        &s.info.model
    } else {
        &s.totals.model
    };
    govrun_tui::sanitize(m)
}

/// The left of the row under the input, at `level`: the Warden's face (its
/// one place in the harness), the model, then `3 recorded · context 12% ·
/// $0.02` (enforced: `3 checked`), with ` · 1 blocked` only when one was.
/// `brand` is the brand words before the model (standalone only, `""`
/// otherwise).
pub(crate) fn footer_left(s: &PaneState, p: Pal, brand: &str, level: Level) -> Vec<Span<'static>> {
    let (mut head, facts) = footer_left_parts(s, p, brand, level);
    head.extend(facts);
    head
}

/// [`footer_left`] in two parts: the head (face, folder/branch, model) and
/// the facts after it (counts, context, spend; led by the separator when
/// the head has something to separate from).
pub(crate) fn footer_left_parts(
    s: &PaneState,
    p: Pal,
    brand: &str,
    level: Level,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let blocked = blocked_count(s);
    let word = if s.info.enforced {
        "checked"
    } else {
        "recorded"
    };
    // The small Warden heads the row in every state: its pose says what
    // the agent is doing; the wait line above the input says it in words.
    let mut v: Vec<Span<'static>> = s.warden_spans(p);
    v.push(Span::raw(" "));
    let mut first = true;
    // Where the session is: the shell's folder, and its branch (a tile's
    // border already names the branch).
    // Place 4: no folder at all, the bar kept instead (the ladder's step
    // before the bar-less forms).
    if let Some((cwd, branch)) = s.place.as_ref().filter(|_| level.place != 4) {
        let (max, branch) = match level.place {
            2 => (
                crate::place::CWD_MAX,
                branch.as_deref().filter(|_| !s.info.tile),
            ),
            3 => (
                crate::place::CWD_SHORT,
                branch.as_deref().filter(|_| !s.info.tile),
            ),
            1 => (crate::place::CWD_MAX, None),
            _ => (crate::place::CWD_SHORT, None),
        };
        v.push(Span::styled(
            crate::place::place_text(cwd, branch, max),
            p.fg(MUTED),
        ));
        first = false;
    }
    let mut sep = |v: &mut Vec<Span<'static>>| {
        if first {
            first = false;
        } else {
            v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        }
    };
    if level.model {
        sep(&mut v);
        let text = if level.brand { brand } else { "" };
        let m = if level.mode {
            footer_model(s)
        } else {
            model_only(s)
        };
        v.push(Span::styled(format!("{text}{m}"), p.fg(SECONDARY)));
    }
    let head = v;
    let mut v: Vec<Span<'static>> = Vec::new();
    if !first {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
    }
    v.push(Span::styled(
        format!("{} {word}", s.recorded),
        p.fg(SECONDARY),
    ));
    if blocked > 0 {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        v.push(Span::styled(format!("{blocked} blocked"), p.fg(DANGER)));
    }
    // Audit rows that never landed: said until the session ends.
    if let Some(text) = govrun_audit::missing_text(s.audit_missing) {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        v.push(Span::styled(text, p.fg(DANGER)));
    }
    // The floor's blocks, apart from the policy's, when there are any.
    let floor = crate::pane::floor_blocks(s);
    if floor > 0 {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        v.push(Span::styled(format!("{floor} floor"), p.fg(DANGER)));
    }
    if s.auto_approve {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        v.push(Span::styled(AUTO_APPROVE_WORD, p.fg(SECONDARY)));
    }
    if let Some(n) = crate::pane::screens_text(s) {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        v.push(Span::styled(n, p.fg(SECONDARY)));
    }
    // The next scheduled task (`/schedule-task`), only while one exists.
    if let Some(t) = &s.schedule_tag {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        let tone = if t.contains("paused") {
            WARNING
        } else {
            SECONDARY
        };
        v.push(Span::styled(t.clone(), p.fg(tone)));
    }
    // A list overlay holds the keys; say an ask is waiting behind it.
    let asks = s.asks_open();
    if s.list.is_some() && asks > 0 {
        let word = if asks == 1 { "ask" } else { "asks" };
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        v.push(Span::styled(
            format!("{asks} {word} waiting"),
            p.fg(WARNING),
        ));
    }
    // `context –` until the loop's first reading (its first status); the
    // bar, with the window, once there is one.
    if level.ctx {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        let read = s.ctx.is_some() || s.model_round > 0;
        match context_bar_span(s, p).filter(|_| level.bar && read) {
            Some(bar) => v.push(bar),
            None => {
                let pct = (s.ctx.is_some() || s.model_round > 0)
                    .then(|| context_pct_of(&context_short(s, Pal(false))).unwrap_or(0));
                let band = match context_band(pct.unwrap_or(0)) {
                    "danger" => p.fg(DANGER),
                    "warning" => p.fg(WARNING),
                    _ => p.fg(SECONDARY),
                };
                v.push(Span::styled(
                    pct.map_or(
                        govrun_tui::glyph("context –", "context -").to_string(),
                        |pct| format!("context {pct}%"),
                    ),
                    band,
                ));
            }
        }
    }
    // The spend (against the session budget when one is set), then what
    // the savers kept off it; both fold away together.
    if level.spend {
        v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
        v.push(Span::styled(
            crate::pane::footer_spend_text(s),
            p.fg(SECONDARY),
        ));
        if let Some(saved) = crate::pane::saved_text(s) {
            v.push(Span::styled(FACT_SEP, p.fg(MUTED)));
            v.push(Span::styled(saved, p.fg(SECONDARY)));
        }
    }
    (head, v)
}

/// The facts without the model, fitted to `width` by dropping the spend,
/// then the context (tests, `status_line_text`).
pub(crate) fn status_spans(s: &PaneState, width: usize, p: Pal) -> Vec<Span<'static>> {
    let mut last = Vec::new();
    for (level, bar) in [
        (LEVELS[3], true),
        (LEVELS[3], false),
        (LEVELS[4], false),
        (LEVELS[5], false),
    ] {
        let level = Level {
            model: false,
            bar,
            ..level
        };
        last = footer_left(s, p, "", level);
        if width_of(&last) <= width {
            return last;
        }
    }
    last
}

/// The input's placeholder while the model's question waits.
pub const QUESTION_PLACEHOLDER: &str = "answer, or 1-5, Enter skips";

/// The input's placeholder while a turn runs: how to steer it, on screen
/// rather than discovered.
pub fn running_placeholder(_s: &PaneState) -> String {
    "Enter queues the next message · Ctrl-C stops".to_string()
}

/// The facts row as text (tests): the face and the counts.
pub fn status_line_text(s: &PaneState, width: usize) -> String {
    status_spans(s, width, Pal(false))
        .iter()
        .map(|s| s.content.as_ref())
        .collect()
}

/// The facts after the face (tests).
#[cfg(test)]
pub(crate) fn status_facts_text(s: &PaneState, width: usize) -> String {
    let line = status_line_text(s, width);
    line.get(FACE_COLS + 1..).unwrap_or("").to_string()
}

fn blocked_count(s: &PaneState) -> usize {
    crate::pane::blocked_calls(s) as usize
}

/// `CONTEXT ▓▓▓▓░░░░░░ 41% · 82k of 200k`: the bar, the share and the
/// tokens (the rest of the loop's context line stays in the drawer).
fn context_short(s: &PaneState, p: Pal) -> String {
    // The loop's reported tokens first (`~` marks an estimate), one
    // formatter for the status line, the drawer and the column.
    let text = match s.context_shown() {
        Some((tokens, pct)) => format!("{} · {tokens}", crate::pane::context_bar(pct)),
        None => s
            .context_line
            .split(" · ")
            .take(2)
            .collect::<Vec<_>>()
            .join(" · "),
    };
    if p.0 {
        text
    } else {
        text.replace('▓', "#").replace('░', "-")
    }
}

/// The footer's left part: `claude-sonnet-5 · effort medium · watch only`;
/// `effort –` when unset (the provider's own default), `effort n/a` when
/// the model cannot map the level. The loop re-reads it after `/model`.
pub fn footer_model(s: &PaneState) -> String {
    let model = if s.totals.model.trim().is_empty() {
        govrun_tui::sanitize(&s.model_pair(&s.info.model))
    } else {
        govrun_tui::sanitize(&s.model_pair(&s.totals.model))
    };
    // Effort only when a level is set, never `effort –`.
    match s.totals.effort {
        Some(_) => format!("{model} · {} · {}", zone(s), s.totals.effort_status()),
        None => format!("{model} · {}", zone(s)),
    }
}

/// The one row under the input, for `width` columns: on the left the face,
/// the model (standalone: the brand words before it and the mode after),
/// the counts, the context and the spend; on the right the key hints. When
/// they do not fit, the brand goes, then the spend, the context and the
/// mode, then whole hints drop from the end (in a tile; standalone the
/// hints take a second row). A single message (a warning, the
/// completions) still takes the second line.
#[cfg(test)]
pub(crate) fn footer_lines(s: &PaneState, width: usize, p: Pal) -> Vec<Line<'static>> {
    footer_lines_split(s, width, p).0
}

/// Screens with fewer rows than this keep the dropping ladder: a wrapped
/// status row would squeeze the transcript.
const WRAP_MIN_ROWS: u16 = 14;

/// [`footer_lines`] and how many of its rows are status facts (the rest
/// are the hints row); standalone, a narrow window wraps the facts onto a
/// second row instead of dropping them.
pub(crate) fn footer_lines_split(
    s: &PaneState,
    width: usize,
    p: Pal,
) -> (Vec<Line<'static>>, usize) {
    footer_lines_rows(s, width, true, p)
}

/// The wrapped form, or `None` when the facts fit on one row as before.
fn footer_wrapped(
    s: &PaneState,
    width: usize,
    brand: &str,
    mut right: Vec<Span<'static>>,
    p: Pal,
) -> Option<(Vec<Line<'static>>, usize)> {
    if width_of(&footer_left(s, p, brand, LEVELS[0])) <= width
        || width_of(&footer_left(s, p, brand, LEVELS[1])) <= width
    {
        return None;
    }
    let base = LEVELS[1];
    let heads = [
        Level {
            brand: true,
            ..base
        },
        base,
        Level { place: 3, ..base },
        Level { place: 0, ..base },
        Level { place: 4, ..base },
        Level {
            mode: false,
            place: 4,
            ..base
        },
        Level {
            model: false,
            mode: false,
            place: 0,
            ..base
        },
    ];
    let head_of = |lv: Level| footer_left_parts(s, p, brand, lv).0;
    let mut a = head_of(heads[heads.len() - 1]);
    for lv in heads {
        let h = head_of(lv);
        if width_of(&h) <= width {
            a = h;
            break;
        }
    }
    let facts = [
        base,
        Level { bar: false, ..base },
        Level {
            bar: false,
            spend: false,
            ..base
        },
        Level {
            bar: false,
            spend: false,
            ctx: false,
            ..base
        },
    ];
    let facts_of = |lv: Level| {
        let mut f = footer_left_parts(s, p, brand, lv).1;
        if f.first().is_some_and(|x| x.content.as_ref() == FACT_SEP) {
            f.remove(0);
        }
        f
    };
    let mut b = facts_of(facts[facts.len() - 1]);
    for lv in facts {
        let f = facts_of(lv);
        if width_of(&f) <= width {
            b = f;
            break;
        }
    }
    while right.len() > 1 && width_of(&right) > width {
        drop_hint(&mut right, s.drawer);
    }
    let bw = width_of(&b);
    let rw = width_of(&right);
    if bw + 2 + rw <= width {
        b.push(Span::raw(" ".repeat(width - bw - rw)));
        b.extend(right);
        return Some((vec![Line::from(a), Line::from(b)], 2));
    }
    let mut third = vec![Span::raw(" ".repeat(width.saturating_sub(rw)))];
    third.extend(right);
    Some((vec![Line::from(a), Line::from(b), Line::from(third)], 2))
}

fn footer_lines_rows(
    s: &PaneState,
    width: usize,
    wrap: bool,
    p: Pal,
) -> (Vec<Line<'static>>, usize) {
    if wrap && !s.info.hosted {
        let cols = width + 2 * GUTTER as usize;
        let brand = if s.info.tile { "" } else { status_brand(cols) };
        if let Some(r) = footer_wrapped(s, width, brand, footer_spans(s, p), p) {
            return r;
        }
    }
    let v = footer_lines_ladder(s, width, p);
    let n = v.len().saturating_sub(1).max(1);
    // Two rows from the ladder: the second is the hints.
    (v, n)
}

fn footer_lines_ladder(s: &PaneState, width: usize, p: Pal) -> Vec<Line<'static>> {
    let mut right = footer_spans(s, p);
    let cols = width + 2 * GUTTER as usize;
    let brand = if s.info.tile { "" } else { status_brand(cols) };
    // The widest left that fits beside the hints; in a tile (one row), beside
    // at least the first hint, or both answers while an ask waits.
    let floor = hint_floor(s, &right);
    let first_hint = width_of(&right).min(
        right
            .iter()
            .take(floor.max(2))
            .map(|x| x.content.width())
            .sum(),
    );
    let need = |l: &Vec<Span<'static>>, hints: usize| width_of(l) + 2 + hints <= width;
    // The model and the count are the last to go: whole hints drop first.
    let levels = ladder();
    let keep = levels.len() - 1;
    let mut left = footer_left(s, p, brand, levels[keep]);
    let mut chosen = false;
    // Standalone, the hints never push facts off the row: only the three
    // widest levels may share the row with them.
    let beside = if s.info.hosted { keep } else { 4 };
    // The bar is kept over sharing the row with the hints: when a bar form
    // fits the row alone, the bar-less forms wait.
    let bar_fits_alone = !s.info.hosted
        && levels
            .iter()
            .filter(|lv| lv.bar)
            .any(|lv| width_of(&footer_left(s, p, brand, *lv)) <= width);
    for level in &levels[..beside] {
        if !level.bar && bar_fits_alone {
            continue;
        }
        let l = footer_left(s, p, brand, *level);
        if need(&l, width_of(&right)) {
            left = l;
            chosen = true;
            break;
        }
    }
    if !chosen {
        // Standalone the hints take a second row, so the left only has to
        // fit the row; in a tile at least the first hint stays beside it.
        let mut found = false;
        for level in &levels[..keep] {
            let l = footer_left(s, p, brand, *level);
            let fits = if s.info.hosted {
                need(&l, first_hint)
            } else {
                width_of(&l) <= width
            };
            if fits {
                left = l;
                found = true;
                break;
            }
        }
        // Not even that: the face and the counts alone.
        if !found && s.info.hosted {
            left = footer_left(s, p, brand, levels[keep]);
        }
    }
    let lw = width_of(&left);
    // A hint list is `key what` pairs: drop the last pair.
    while s.info.hosted && right.len() > floor.max(1) && lw + 2 + width_of(&right) > width {
        drop_hint(&mut right, s.drawer);
    }
    let rw = width_of(&right);
    if lw + 2 + rw <= width {
        let mut v = left;
        v.push(Span::raw(" ".repeat(width - lw - rw)));
        v.extend(right);
        return vec![Line::from(v)];
    }
    // The hints' own row stays one row too: whole hints drop from the end
    // by width, as in a tile, never a wrapped or cut hint.
    while right.len() > 1 && width_of(&right) > width {
        drop_hint(&mut right, s.drawer);
    }
    let rw = width_of(&right);
    let mut second = vec![Span::raw(" ".repeat(width.saturating_sub(rw)))];
    second.extend(right);
    vec![Line::from(left), Line::from(second)]
}

/// How many of `right`'s spans a tile keeps beside the facts while an ask
/// waits: `y allow` and `n deny`, so both answers stay on the row however
/// long the ask's hint row is; else 0 (the first hint, as before).
fn hint_floor(s: &PaneState, right: &[Span<'static>]) -> usize {
    let answers = s.ask.is_some()
        && s.input.is_empty()
        && right.len() >= 5
        && right[0].content.as_ref() == "y"
        && right[3].content.as_ref() == "n";
    if answers { 5 } else { 0 }
}

/// Over this many rows the notice row is always there, blank
/// while no notice shows, so the frame does not move when one comes; at
/// this many or fewer it is drawn only while a notice shows.
pub const NOTICE_ROW_ALWAYS_OVER: u16 = 24;

/// The row directly under the status line: the latest notice
/// for [`crate::pane::NOTICE_SHOWN`], muted; blank while none shows on a
/// screen over [`NOTICE_ROW_ALWAYS_OVER`] rows; `None` (no row) while none
/// shows on a smaller one.
pub(crate) fn notice_line(s: &PaneState, width: usize, rows: u16, p: Pal) -> Option<Line<'static>> {
    match s.notice_shown() {
        Some(t) => Some(Line::from(Span::styled(
            crate::pane::fit_shown(t, width),
            p.fg(MUTED),
        ))),
        None if rows > NOTICE_ROW_ALWAYS_OVER => Some(Line::raw("")),
        None => None,
    }
}

/// [`footer_lines`] with the notice row directly under the status line
/// (its first row), for a screen `rows` tall.
pub(crate) fn footer_with_notice(
    s: &PaneState,
    width: usize,
    rows: u16,
    p: Pal,
) -> Vec<Line<'static>> {
    let (mut v, facts) = if rows >= WRAP_MIN_ROWS {
        footer_lines_split(s, width, p)
    } else {
        footer_lines_rows(s, width, false, p)
    };
    if let Some(n) = notice_line(s, width, rows, p) {
        v.insert(facts.min(v.len()), n);
    }
    v
}

/// The notice row as text (tests): `None` when no row is drawn.
pub fn notice_row_text(s: &PaneState, width: usize, rows: u16) -> Option<String> {
    notice_line(s, width, rows, Pal(false)).map(|l| {
        l.spans
            .iter()
            .map(|x| x.content.as_ref())
            .collect::<String>()
    })
}

/// The drawer's hints in the order they give way: `Enter`, then `↑/↓`,
/// then `Tab`; `g close`, the way out, stays.
const DRAWER_DROP_ORDER: [&str; 3] = ["Enter", "↑/↓", "Tab"];

/// A hint's key as drawn: the arrows spelled out in an ASCII terminal.
pub(crate) fn key_text(k: &str) -> String {
    if govrun_tui::ascii_terminal() {
        k.replace("↑/↓", "up/down").replace("←/→", "left/right")
    } else {
        k.to_string()
    }
}

/// Drops one whole hint from `right` (`key what` pairs and their gaps):
/// in the drawer the next of [`DRAWER_DROP_ORDER`], else the last pair.
fn drop_hint(right: &mut Vec<Span<'static>>, drawer: bool) {
    let key_at = |k: &str| {
        (0..right.len())
            .step_by(3)
            .find(|&i| right[i].content.as_ref() == key_text(k))
    };
    let at = if drawer {
        DRAWER_DROP_ORDER.iter().find_map(|k| key_at(k))
    } else {
        None
    };
    match at {
        // A later pair takes its ` · ` before it; the first its own after.
        Some(i) if i > 0 => {
            right.drain(i - 1..(i + 2).min(right.len()));
        }
        Some(_) => {
            right.drain(0..3.min(right.len()));
        }
        None => right.truncate(right.len().saturating_sub(3)),
    }
}

/// The attachment chips above the input, cut to `width` columns; `None`
/// with none attached.
pub fn chips_line(s: &PaneState, width: usize) -> Option<String> {
    if s.chips.is_empty() {
        return None;
    }
    let all = s
        .chips
        .iter()
        .map(crate::attach::Chip::label)
        .collect::<Vec<_>>()
        .join("  ");
    Some(format!(" {} ", fit(&all, width.saturating_sub(2))))
}

/// The footer: the four hints, or the overlay's own keys, or a hint.
pub(crate) fn footer_spans(s: &PaneState, p: Pal) -> Vec<Span<'static>> {
    // The first Ctrl-C's hint, for two seconds; never over the drawer's
    // own keys.
    if s.ctrl_c_hint() && !s.drawer_focus {
        return vec![Span::styled(crate::pane::CTRL_C_HINT, p.fg(WARNING))];
    }
    if let Some(h) = &s.hint {
        return vec![Span::styled(h.clone(), p.fg(WARNING))];
    }
    // A reached budget holds the row until `/budget` raises it.
    if !s.running
        && s.ask.is_none()
        && s.list.is_none()
        && !s.drawer_focus
        && let Some(line) = s.budget_reached_line()
    {
        return vec![Span::styled(line, p.fg(WARNING))];
    }
    let ask_row;
    let hints: &[(&str, &str)] = if let Some(c) = &s.key_card {
        c.hints()
    } else if let Some(c) = &s.deleg_card {
        c.hints()
    } else if let Some(c) = &s.decide_card {
        c.hints()
    } else if let Some(c) = &s.decision_pick {
        c.hints()
    } else if let Some(l) = &s.list {
        list_hints(l)
    } else if s.picker.is_some() {
        &[
            ("↑/↓ ←/→ j/k", "choose"),
            ("Enter", "switch"),
            ("Esc", "close"),
        ]
    } else if s.keys_open {
        &[("↑/↓", "scroll"), ("?", "close"), ("Esc", "close")]
    } else if s.drawer && s.drawer_focus {
        &DRAWER_HINTS
    } else if s.drawer && s.ask.is_some() && s.input.is_empty() {
        ask_row = ask_hints(s);
        &ask_row
    } else if s.drawer {
        &PINNED_HINTS
    } else if s.ask.is_some() && s.input.is_empty() {
        // An ask waits: y and n answer it, Enter sends nothing.
        ask_row = ask_hints(s);
        &ask_row
    } else {
        &FOOTER_HINTS
    };
    let mut v = Vec::new();
    for (i, (k, what)) in hints.iter().enumerate() {
        if i > 0 {
            v.push(Span::raw(HINT_GAP));
        }
        // A bold key and its muted word, three spaces between hints.
        v.push(Span::styled(key_text(k), p.bold(TEXT)));
        v.push(Span::styled(format!(" {what}"), p.fg(MUTED)));
    }
    // Voice on, the input empty, the plain row: the talk key, dim.
    let plain_row =
        std::ptr::eq(hints, &FOOTER_HINTS[..]) || std::ptr::eq(hints, &PINNED_HINTS[..]);
    if plain_row && s.voice.on && s.input.is_empty() && !s.voice.busy() {
        v.push(Span::raw(HINT_GAP));
        v.push(Span::styled(s.voice.talk_hint(), p.fg(MUTED)));
    }
    v
}

/// The compact face appears only where both it and the descriptor fit.
pub const WELCOME_BOT_COLS: usize = 48;
/// The compact face's width in columns.
const WELCOME_FACE_COLS: usize = 13;

/// The welcome face's compact scale where width and height allow it.
pub fn welcome_bot_scale(
    _s: &PaneState,
    _area: Rect,
    width: usize,
    room: usize,
) -> Option<govrun_mascot::Scale> {
    if width >= WELCOME_BOT_COLS && room >= MASCOT_MIN_ROWS as usize {
        Some(govrun_mascot::Scale::Compact)
    } else {
        None
    }
}

/// The welcome's claim line for `text_w` columns: the long form, the short
/// form, or none.
fn welcome_line_for(text_w: usize) -> Option<&'static str> {
    [govrun_tui::WELCOME_LINE, govrun_tui::WELCOME_LINE_SHORT]
        .into_iter()
        .find(|l| l.width() <= text_w)
}

/// The welcome, bare: the bot (at `scale`, when on) beside `GovRun`,
/// `harness by SecureVector` (the model and mode are the header's and the
/// footer's, not repeated here), then one muted hint line and, while no app is
/// connected, the off note (`detection_off_note`, and the launcher line when it is on). No
/// command list: `/` opens the palette. Under the wordmark sits the claim
/// ([`govrun_tui::WELCOME_LINE`]). The bot goes when `max_rows` is fewer than
/// its rows; then, only as far as rows run short, the launcher line goes
/// first, then the app note, then the hints, then the claim; the wordmark
/// stays.
pub fn bare_welcome(
    s: &PaneState,
    width: usize,
    max_rows: usize,
    scale: Option<govrun_mascot::Scale>,
    p: Pal,
) -> Vec<Line<'static>> {
    let mut bot: Vec<Line<'static>> = match scale {
        Some(_) if s.info.mascot => (0..MASCOT_MIN_ROWS as usize)
            .map(|i| compact_welcome_face_row(i, block_face(s), p))
            .collect(),
        _ => Vec::new(),
    };
    let text = |bot: &[Line<'static>]| {
        if bot.is_empty() {
            width
        } else {
            width.saturating_sub(WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP)
        }
    };
    // Too few rows for the bot: it goes, and the text takes the width.
    if bot.len() > max_rows {
        bot.clear();
    }
    let text_w = text(&bot);
    let hint = welcome_hint(text_w, s.drawer);
    // The title on one row: the name, then who makes it where it fits.
    let mut title = vec![Span::styled(fit(govrun_tui::PRODUCT, text_w), p.bold(TEXT))];
    let by = format!(", {}", govrun_tui::HARNESS_BY);
    if govrun_tui::PRODUCT.width() + by.width() <= text_w {
        title.push(Span::styled(by, p.fg(SECONDARY)));
    }
    let mut right: Vec<Line<'static>> = vec![Line::from(title)];
    // At most four rows under the title, in the order they give
    // way from the end: what to do, the mode, the grow line, detection.
    let mut under: Vec<Line<'static>> = Vec::new();
    if !hint.is_empty() {
        under.push(Line::styled(hint, p.fg(MUTED)));
    }
    under.extend(welcome_under(s, width, text_w, p));
    let mut groups: Vec<Vec<Line<'static>>> = Vec::new();
    // A blank row between the title and what is under it, kept with the
    // first row.
    let mut first = true;
    for l in under {
        if first {
            groups.push(vec![Line::raw(""), l]);
            first = false;
        } else {
            groups.push(vec![l]);
        }
    }
    let text_rows = max_rows;
    // The claim under the wordmark gives way after the rows under it, before
    // the title.
    let claim = welcome_line_for(text_w).filter(|_| text_rows >= 2);
    let reserved = usize::from(claim.is_some());
    // Exactly one row left after the title and the claim: the first row
    // under them, without its blank.
    let first_row = groups.first().and_then(|g| g.last().cloned());
    while !groups.is_empty()
        && right.len() + reserved + groups.iter().map(Vec::len).sum::<usize>() > text_rows
    {
        groups.pop();
    }
    let none_left = groups.is_empty();
    right.extend(groups.into_iter().flatten());
    if let (true, Some(row)) = (none_left && right.len() + reserved < text_rows, first_row) {
        right.push(row);
    }
    if let Some(line) = claim {
        right.insert(1, Line::styled(line, p.bold(TEXT)));
    }
    right.truncate(text_rows);
    let bot_w = width.saturating_sub(text_w + govrun_tui::WELCOME_GAP);
    // The face is centred on the text block (the wordmark, the claim, a
    // blank, the hints); a block shorter than the face leaves the face on top and the
    // text centred on it.
    let (face_top, top) = if bot.is_empty() {
        (0, 0)
    } else if right.len() >= bot.len() {
        ((right.len() - bot.len()) / 2, 0)
    } else {
        (0, (bot.len() - right.len()) / 2)
    };
    let n = (face_top + bot.len()).max(top + right.len()).min(max_rows);
    (0..n)
        .map(|i| {
            let mut spans = Vec::new();
            if !bot.is_empty() {
                let b = i.checked_sub(face_top).and_then(|k| bot.get(k));
                let pad = bot_w.saturating_sub(b.map_or(0, Line::width));
                if let Some(b) = b {
                    spans.extend(b.spans.iter().cloned());
                }
                spans.push(Span::raw(" ".repeat(pad + govrun_tui::WELCOME_GAP)));
            }
            if let Some(r) = i.checked_sub(top).and_then(|k| right.get(k)) {
                spans.extend(r.spans.iter().cloned().map(|x| x.patch_style(r.style)));
            }
            Line::from(spans)
        })
        .collect()
}

/// The welcome's what-to-do line for `text_w` columns: whole hints, dropped
/// from the end; empty when none fits.
fn welcome_hint(text_w: usize, drawer: bool) -> String {
    let mut hint = String::new();
    // With the drawer open its own title says `g hides this`.
    let parts = if drawer {
        &WELCOME_HINTS[..1]
    } else {
        &WELCOME_HINTS[..]
    };
    for part in parts {
        let next = if hint.is_empty() {
            part.to_string()
        } else {
            format!("{hint}  ·  {part}")
        };
        if next.width() > text_w {
            break;
        }
        hint = next;
    }
    hint
}

/// The welcome's rows under its hint: the mode, the hosted line,
/// and the detection note while no app is connected.
fn welcome_under(s: &PaneState, width: usize, text_w: usize, p: Pal) -> Vec<Line<'static>> {
    let mut under: Vec<Line<'static>> = Vec::new();
    if let Some(mode) = mode_welcome(s.info.enforced, s.auto_approve) {
        under.push(Line::styled(fit(mode, text_w), p.fg(MUTED)));
    }
    if s.info.hosted {
        // Hosted beside the view: what this is.
        let line = hosted_welcome(width, text_w);
        under.push(Line::styled(fit(line, text_w), p.fg(MUTED)));
    }
    // The launcher hint is not on the welcome: `?` and /help list it.
    if !s.info.connected {
        let note = detection_off_note(s.info.app_installed, text_w);
        under.push(Line::styled(fit(&note, text_w), p.fg(SECONDARY)));
    }
    // Keyless search, muted, last: the first row to give way.
    if s.search_keyless {
        under.push(Line::styled(fit(KEYLESS_WELCOME, text_w), p.fg(MUTED)));
    }
    under
}

/// The welcome's row while search is keyless and no search MCP server is
/// on.
pub const KEYLESS_WELCOME: &str = "search: keyless (instant answers and Wikipedia only)";

/// True when the top of the harness is the mascot block for `area`: the
/// face is on, the screen is the harness's own (alone or in a launcher
/// tile, which mirrors it), and the terminal has at least
/// [`MASCOT_BLOCK_MIN_ROWS`] rows and [`MASCOT_BLOCK_MIN_COLS`] columns.
pub fn mascot_block_shows(s: &PaneState, area: Rect) -> bool {
    s.info.mascot
        && (s.info.standalone || s.info.tile)
        && area.height >= MASCOT_BLOCK_MIN_ROWS
        && area.width >= MASCOT_BLOCK_MIN_COLS
}

/// `r` with the mascot block on top: the header is the block's
/// [`MASCOT_MIN_ROWS`] rows and the transcript starts one blank row under
/// it (its bottom stays).
pub fn regions_block(area: Rect, mut r: Regions) -> Regions {
    let rows = MASCOT_MIN_ROWS;
    r.header = Rect::new(area.x, area.y, area.width, rows);
    let top = area.y + rows + 1;
    let bottom = r.transcript.bottom().max(top);
    r.transcript.y = top;
    r.transcript.height = bottom - top;
    r
}

/// The head's face: the state the status line's face shows, in the same
/// grammar, at the tick it moves at (still with reduced motion, on the
/// light theme and for the alerts).
pub(crate) fn block_face(s: &PaneState) -> HeadFace {
    let (state, tick) = s.warden();
    (state, govrun_tui::warden_tick(state, tick))
}

/// The context bar's ten cells for `pct`, one per tenth, a started tenth
/// filled: `▰▱▱▱▱▱▱▱▱▱`, or `[#.........]` where the welcome face draws
/// its ASCII surface ([`face_ascii`]: no colour or an ASCII terminal), so
/// the bar and the face switch together.
pub fn context_bar_cells(pct: u64, p: Pal) -> String {
    let filled = pct.div_ceil(10).min(10) as usize;
    let ascii = face_ascii(p);
    let pick = |fancy: &'static str, plain: &'static str| {
        govrun_tui::glyphs::glyph_in(ascii, fancy, plain)
    };
    format!(
        "{}{}{}{}",
        pick("", "["),
        pick("▰", "#").repeat(filled),
        pick("▱", ".").repeat(10 - filled),
        pick("", "]"),
    )
}

/// The context bar's colour band: muted under the demotion threshold
/// ([`govrun_context::DEMOTE_AT_PCT`], 40%), warning from there to the
/// compaction soft cap (the session's, 60% by default), danger from the
/// cap on. With the soft cap at or under 40% the warning band is empty.
pub fn context_bar_band(pct: u64, soft_cap: u8) -> &'static str {
    let cap = if soft_cap == 0 {
        crate::wiring::DEFAULT_SOFT_CAP_PCT
    } else {
        soft_cap
    };
    let demote = govrun_context::DEMOTE_AT_PCT.min(cap);
    if pct >= u64::from(cap) {
        "danger"
    } else if pct >= u64::from(demote) {
        "warning"
    } else {
        "muted"
    }
}

/// `context ▰▱▱▱▱▱▱▱▱▱ 8% of 200k` and its colour: the share and the
/// window from [`PaneState::context_shown`] (the status line's `context
/// 8%` reads the same), which divides by the picked model's context window
/// from the catalog (`info.window`, set from the loop's
/// `agent.model().context_window`), never a constant. `None` without a
/// window or a context line.
pub(crate) fn context_bar_span(s: &PaneState, p: Pal) -> Option<Span<'static>> {
    // The share and the window come from one reading, so they agree:
    // `<used> of <window>` from `context_tokens(n, info.window)`, or the
    // loop's own line before its first report.
    let (tokens, pct) = s.context_shown()?;
    let window = match tokens.rsplit_once(" of ") {
        Some((_, w)) => w.to_string(),
        None if s.info.window > 0 => govrun_core::tokens_text(u64::from(s.info.window)),
        None => return None,
    };
    let style = match context_bar_band(pct, s.totals.soft_cap) {
        "danger" => p.fg(DANGER),
        "warning" => p.fg(WARNING),
        _ => p.fg(MUTED),
    };
    Some(Span::styled(
        format!("context {} {pct}% of {window}", context_bar_cells(pct, p)),
        style,
    ))
}

/// The mascot block's four text rows beside the face, `width` columns:
/// row 0 empty, rows 1 and 2 the block wordmark (`N waiting` at the right
/// of row 1), row 3 `0.1.0 · harness by SecureVector`. Nothing else, before
/// or after a task. Under [`govrun_tui::BLOCK_COLS`] columns, or without
/// glyphs or colour, row 1 is the one-row header and the rest is empty.
pub(crate) fn block_text_rows(
    s: &PaneState,
    width: usize,
    p: Pal,
) -> [(Vec<Span<'static>>, Vec<Span<'static>>); 4] {
    let waiting = s.asks_open();
    let right = if waiting > 0 {
        vec![Span::styled(format!("{waiting} waiting"), p.fg(WARNING))]
    } else {
        Vec::new()
    };
    let gap = if right.is_empty() { 0 } else { 2 };
    let block = p.0
        && govrun_tui::wordmark_is_block(govrun_mascot::ColorMode::TrueColor)
        && width >= govrun_tui::BLOCK_COLS + gap + width_of(&right);
    if !block {
        return [
            header_spans(s, width, p),
            (Vec::new(), Vec::new()),
            (Vec::new(), Vec::new()),
            (Vec::new(), Vec::new()),
        ];
    }
    let [top, bottom] = govrun_tui::BLOCK_ROWS;
    let version = govrun_tui::sanitize(&s.info.version);
    let byline_row = |byline: u8| {
        let mut v = Vec::new();
        if !version.is_empty() {
            v.push(Span::styled(version.clone(), p.fg(SECONDARY)));
        }
        let mut by = byline_spans(byline, p);
        if version.is_empty() {
            if let Some(first) = by.first_mut() {
                *first = Span::styled(
                    first
                        .content
                        .trim_start_matches(' ')
                        .trim_start_matches("· ")
                        .to_string(),
                    first.style,
                );
            }
        }
        v.extend(by);
        v
    };
    let byline = [2u8, 1, 0]
        .into_iter()
        .map(byline_row)
        .find(|v| width_of(v) <= width)
        .unwrap_or_else(|| byline_row(0));
    [
        (Vec::new(), Vec::new()),
        (vec![Span::styled(top, p.bold(ACCENT))], right),
        (vec![Span::styled(bottom, p.bold(ACCENT))], Vec::new()),
        (byline, Vec::new()),
    ]
}

/// Draws the mascot block into `rect` (its [`MASCOT_MIN_ROWS`] rows): the
/// welcome's face at the gutter, the text rows [`WELCOME_GAP`] columns
/// beside it, a right part (`1 waiting`) at the right gutter.
///
/// [`WELCOME_GAP`]: govrun_tui::WELCOME_GAP
fn draw_mascot_block(f: &mut Frame, rect: Rect, s: &PaneState, p: Pal) {
    let x = rect.x + GUTTER;
    let inner = rect.width.saturating_sub(2 * GUTTER);
    let face_w = (WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP) as u16;
    let text_x = x + face_w;
    let text_w = inner.saturating_sub(face_w);
    let frame = block_face(s);
    let rows = block_text_rows(s, text_w as usize, p);
    for (i, (left, right)) in rows.into_iter().enumerate() {
        let y = rect.y + i as u16;
        if y >= rect.bottom() {
            break;
        }
        f.render_widget(
            Paragraph::new(compact_welcome_face_row(i, frame, p)),
            Rect::new(x, y, (WELCOME_FACE_COLS as u16).min(inner), 1),
        );
        let rw = width_of(&right) as u16;
        f.render_widget(
            Paragraph::new(Line::from(left)),
            Rect::new(text_x, y, text_w, 1),
        );
        if rw > 0 && rw <= text_w {
            f.render_widget(
                Paragraph::new(Line::from(right)),
                Rect::new(rect.right() - GUTTER - rw, y, rw, 1),
            );
        }
    }
}

/// The empty input box's hint (the newline key is in `?`).
pub const INPUT_HINT: &str = "type a task";

/// The opening note's muted row under the welcome ([`PaneState::opening_note`]),
/// cut to `width`; `None` when there is no note.
pub fn opening_note_line(s: &PaneState, width: usize, p: Pal) -> Option<Line<'static>> {
    let note = govrun_tui::sanitize(s.opening_note.as_deref()?.trim());
    if note.is_empty() {
        return None;
    }
    // Too narrow for the whole note: the floor's short form
    // (`needs 120x30 · harness alone`) rather than a cut sentence.
    let note = match note.split_once("needs ") {
        Some((_, rest)) if note.width() > width => {
            let size = rest.split_whitespace().next().unwrap_or("");
            format!("needs {size} · harness alone")
        }
        _ => note,
    };
    Some(Line::from(Span::styled(fit(&note, width), p.fg(MUTED))))
}

/// True while no turn has run: the welcome block shows.
pub fn fresh(s: &PaneState) -> bool {
    s.turn == 0 && !s.items.iter().any(|i| matches!(i, Item::User(_)))
}

/// Draws the full screen into `area`.
pub fn render(f: &mut Frame, area: Rect, s: &PaneState) {
    let p = Pal(s.info.color);
    // The status line, the notice row under it, the hints.
    let foot = footer_with_notice(
        s,
        area.width.saturating_sub(2 * GUTTER) as usize,
        area.height,
        p,
    );
    // In a launcher tile (hosted or not): no header bar (the tile's border
    // and title say the name; the model line under the input says the
    // model and mode). Full screen keeps it.
    let header = s.info.standalone && !s.info.hosted && !s.info.tile;
    // The agents strip under the input box while there is a team, unless
    // it would leave the transcript under three rows.
    // Decided on the layout without it, so the strip never squeezes a
    // short screen's regions past their edges.
    let base = regions_for(area, s.ask.is_some(), foot.len() as u16, header);
    // The command list (typing `/`) sits under the input box, over the
    // strip's row: no strip while it is open.
    let strip = if base.transcript.height > STRIP_MIN_TRANSCRIPT && s.cmd_list().is_none() {
        crate::strip::strip_line(s, area.width.saturating_sub(2 * GUTTER) as usize, p)
    } else {
        None
    };
    let r = if strip.is_some() {
        regions_strip(area, s.ask.is_some(), foot.len() as u16, header, true)
    } else {
        base
    };
    // The mascot block on top from 80x30: it replaces the
    // one-row header; smaller, the header as before.
    let block = mascot_block_shows(s, area);
    s.block_shown.set(block);
    let r = if block { regions_block(area, r) } else { r };
    let mut r = beside_drawer(area, r, s.drawer);
    // The command list takes the blank row under the input box, then rows
    // from the transcript (it keeps [`STRIP_MIN_TRANSCRIPT`]), never the
    // status line.
    let free = r.footer.y.saturating_sub(r.input.bottom());
    let mut room = free + r.transcript.height.saturating_sub(STRIP_MIN_TRANSCRIPT);
    // An open drawer keeps its title row: the list gives up rows first.
    if s.drawer {
        let inner = drawer_rect(area, &r).height.saturating_sub(2);
        if let Some(spare) = inner.checked_sub(SHORT_DRAWER_ROWS as u16) {
            room = room.min(free + spare);
        }
    }
    let cmd = crate::pane::cmd_lines(s, r.input.width as usize, room as usize, p);
    if let Some((l, _)) = &cmd {
        let up = (l.len() as u16).saturating_sub(free);
        r.input.y = r.input.y.saturating_sub(up);
        r.status.y = r.status.y.saturating_sub(up);
        if let Some(a) = r.ask.as_mut() {
            a.y = a.y.saturating_sub(up);
        }
        r.transcript.height = r.transcript.height.saturating_sub(up);
    }

    if block {
        draw_mascot_block(f, r.header, s, p);
    } else if r.header.height > 0 {
        // Header bar: a filled row, the text at the gutter.
        // The terminal's own background: never painted.
        let bar = Style::default();
        f.render_widget(Paragraph::new("").style(bar), r.header);
        let inner_w = r.header.width.saturating_sub(2 * GUTTER);
        let (left, right) = header_spans(s, inner_w as usize, p);
        let rw = width_of(&right) as u16;
        f.render_widget(
            Paragraph::new(Line::from(left)).style(bar),
            Rect::new(r.header.x + GUTTER, r.header.y, inner_w, 1),
        );
        if rw <= inner_w {
            f.render_widget(
                Paragraph::new(Line::from(right)).style(bar),
                Rect::new(r.header.right() - GUTTER - rw, r.header.y, rw, 1),
            );
        }
    }

    // Transcript, the welcome block on top while fresh.
    let t = r.transcript;
    let h = t.height as usize;
    let (lines, owners) = s.transcript_owned(t.width as usize);
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut owner: Vec<Option<usize>> = Vec::new();
    let is_fresh = fresh(s);
    if is_fresh && h > 0 && block {
        // The welcome's face, wordmark, claim and hint are the block's;
        // its rows under the hint sit under the block, in the text column.
        let note = opening_note_line(s, t.width as usize, p);
        let gap = note.is_some() && !s.info.hosted;
        let used = if lines.is_empty() { 0 } else { lines.len() + 1 }
            + usize::from(note.is_some())
            + usize::from(gap);
        let room = h.saturating_sub(used).max(1);
        let pad = WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP;
        let text_w = (t.width as usize).saturating_sub(pad);
        for l in welcome_under(s, t.width as usize, text_w, p)
            .into_iter()
            .take(room)
        {
            let mut spans = vec![Span::raw(" ".repeat(pad))];
            spans.extend(l.spans.iter().cloned().map(|x| x.patch_style(l.style)));
            rows.push(Line::from(spans));
            owner.push(None);
        }
        if let Some(n) = note {
            if gap && !rows.is_empty() {
                rows.push(Line::raw(""));
                owner.push(None);
            }
            rows.push(n);
            owner.push(None);
        }
        if !rows.is_empty() && !lines.is_empty() {
            rows.push(Line::raw(""));
            owner.push(None);
        }
    } else if is_fresh && h > 0 {
        let note = opening_note_line(s, t.width as usize, p);
        // The note takes one row under the card when there is one; alone
        // (not in a tile) a blank row sets it apart from the card.
        let gap = note.is_some() && !s.info.hosted;
        let used = if lines.is_empty() { 0 } else { lines.len() + 1 }
            + usize::from(note.is_some())
            + usize::from(gap);
        let room = h.saturating_sub(used).max(1);
        let scale = welcome_bot_scale(s, area, t.width as usize, room);
        for l in bare_welcome(s, t.width as usize, room, scale, p) {
            rows.push(l);
            owner.push(None);
        }
        if let Some(n) = note {
            if gap && !rows.is_empty() {
                rows.push(Line::raw(""));
                owner.push(None);
            }
            rows.push(n);
            owner.push(None);
        }
        if !rows.is_empty() && !lines.is_empty() {
            rows.push(Line::raw(""));
            owner.push(None);
        }
    }
    rows.extend(lines);
    owner.extend(owners);
    s.scroll_max.set(Some(if is_fresh {
        0
    } else {
        rows.len().saturating_sub(h)
    }));
    let (start, end) = if is_fresh {
        (0, rows.len().min(h))
    } else {
        let max = rows.len().saturating_sub(h);
        let offset = s.view_scroll(t.width as usize, rows.len(), max);
        let end = rows.len().saturating_sub(offset);
        (end.saturating_sub(h), end)
    };
    f.render_widget(Paragraph::new(rows[start..end].to_vec()), t);
    // A mouse selection: its cells reversed. While one is open every row's
    // text is kept for it (a drag past the edge scrolls); otherwise the
    // visible rows only, for a double or triple click.
    if let Some(sel) = s.text_sel {
        let (a, b) = sel.ordered();
        let buf = f.buffer_mut();
        for y in t.y..t.y + (end - start) as u16 {
            let abs = start + (y - t.y) as usize;
            if abs < a.0 || abs > b.0 {
                continue;
            }
            let from = if abs == a.0 { a.1 } else { 0 };
            let to = if abs == b.0 {
                b.1
            } else {
                t.width.saturating_sub(1)
            };
            for x in from..=to.min(t.width.saturating_sub(1)) {
                if let Some(c) = buf.cell_mut((t.x + x, y)) {
                    c.modifier.insert(Modifier::REVERSED);
                }
            }
        }
    }
    let plain = |l: &Line<'_>| {
        l.spans
            .iter()
            .map(|sp| sp.content.as_ref())
            .collect::<String>()
    };
    let (lines_from, text_lines) = if s.text_sel.is_some() {
        (0, rows.iter().map(plain).collect::<Vec<_>>())
    } else {
        (start, rows[start..end].iter().map(plain).collect())
    };

    // Approval strip.
    if let (Some(a), Some(ar)) = (&s.ask, r.ask) {
        let mut lines = vec![crate::pane::ask_line(s, a, ar.width, p)];
        for (i, word) in ["allow", "deny"].into_iter().enumerate() {
            let on = s.ask_at.min(1) == i;
            let style = if on && p.0 {
                p.on(PILL_FG, WARNING)
            } else if on {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                p.fg(SECONDARY)
            };
            lines.push(Line::from(vec![
                Span::raw("  "),
                // The words padded to one width, so the keys share a column.
                Span::styled(
                    format!(
                        "{} {word:<5} ",
                        if on {
                            govrun_tui::glyph("▸", ">")
                        } else {
                            " "
                        }
                    ),
                    style,
                ),
                Span::styled(
                    // A draft in the input takes the letters and the
                    // arrows: the row says how the ask is answered then.
                    if !s.input.is_empty() && !govrun_agent::question::is_question(a) {
                        if i == 0 {
                            crate::pane::ASK_DRAFT_HINT
                        } else {
                            ""
                        }
                    } else if i == 0 {
                        govrun_tui::glyph("  y · ↑/↓ and Enter", "  y · up/down and Enter")
                    } else {
                        "  n"
                    },
                    p.fg(MUTED),
                ),
            ]));
        }
        f.render_widget(Paragraph::new(lines), ar);
    }

    // Input box: one column of padding inside the border.
    let mut block = govrun_tui::rounded(Block::default().borders(Borders::ALL))
        .border_style(p.fg(BORDER))
        .padding(Padding::horizontal(1));
    // Attachments ride on the box's top edge: `▣ bug.png · 412 KB · ~1.2k tok`.
    if let Some(line) = chips_line(s, (r.input.width as usize).saturating_sub(4)) {
        block = block.title(Line::from(Span::styled(line, p.fg(SECONDARY))));
    }
    let inner = block.inner(r.input);
    let last = s.input.rsplit('\n').next().unwrap_or("");
    let more = s.input.matches('\n').count();
    let room = (inner.width as usize).saturating_sub(if more > 0 { 6 } else { 0 });
    // Voice's words so far, dimmed after the input until they are final.
    let (typed, partial) = crate::pane::with_partial(last, s.voice.partial.as_deref(), room);
    let shown = format!("{typed}{partial}");
    let mut spans = vec![Span::styled(typed, p.fg(TEXT))];
    if !partial.is_empty() {
        spans.push(Span::styled(partial, p.fg(MUTED)));
    }
    if more > 0 {
        spans.push(Span::styled(
            format!("  +{more}{}", govrun_tui::glyph("↵", "")),
            p.fg(MUTED),
        ));
    }
    if !shown.is_empty() {
        // Typed text or voice's words: no placeholder.
    } else if s.input.is_empty()
        && s.ask
            .as_ref()
            .is_some_and(govrun_agent::question::is_question)
    {
        spans = vec![Span::styled(
            fit(QUESTION_PLACEHOLDER, inner.width as usize),
            p.fg(MUTED),
        )];
    } else if s.input.is_empty() && s.running {
        spans = vec![Span::styled(
            fit(&running_placeholder(s), inner.width as usize),
            p.fg(MUTED),
        )];
    } else if s.input.is_empty() {
        spans = vec![Span::styled(INPUT_HINT, p.fg(MUTED))];
    }
    f.render_widget(Paragraph::new(Line::from(spans)).block(block), r.input);
    // Typing `/`: the command list under the box, between it and the
    // status line.
    let mut cmd_hit: Option<(Rect, Vec<Option<usize>>)> = None;
    if let Some((lines, owner)) = cmd {
        let n = lines.len() as u16;
        let rect = Rect::new(r.input.x, r.input.bottom(), r.input.width, n);
        f.render_widget(Clear, rect);
        f.render_widget(Paragraph::new(lines).style(p.bg(BG_CARD)), rect);
        cmd_hit = Some((rect, owner));
    }
    if s.picker.is_none()
        && s.list
            .as_ref()
            .is_none_or(|l| l.kind == crate::list::ListKind::Mention)
        && !s.keys_open
        && !s.drawer_focus
        && s.key_card.is_none()
        && s.deleg_card.is_none()
        && s.decide_card.is_none()
        && s.decision_pick.is_none()
    {
        f.set_cursor_position((inner.x + shown.width().min(room) as u16, inner.y));
    }

    // Footer.
    f.render_widget(Paragraph::new(foot), r.footer);
    // The agents strip.
    if let (Some(line), Some(sr)) = (strip, r.strip) {
        f.render_widget(Paragraph::new(line), sr);
    }

    let mut hits = crate::pane::Hits {
        transcript: t,
        drawer: None,
        drawer_max: 0,
        drawer_top: 0,
        drawer_rows: Vec::new(),
        drawer_all: Vec::new(),
        drawer_height: 0,
        rows: owner[start..end].to_vec(),
        top: start,
        lines_from,
        lines: text_lines,
        picker: None,
        picker_rows: Vec::new(),
        list: None,
        list_rows: Vec::new(),
        strip: r.strip,
        cmdlist: cmd_hit.as_ref().map(|c| c.0),
        cmdlist_rows: cmd_hit.map(|c| c.1).unwrap_or_default(),
    };
    if s.drawer {
        draw_drawer(f, area, &r, s, p, &mut hits);
    }
    if s.keys_open {
        // Modal over the transcript, never over the status line: a short
        // screen scrolls it.
        let over = Rect::new(t.x, t.y, t.width, r.status.y.saturating_sub(t.y));
        draw_keys(f, over, p, s);
    }
    // The picker and the lists cover the input and hint rows too while
    // open (a short hosted tile leaves the transcript a row or two), never
    // the status line.
    let over = Rect::new(t.x, t.y, t.width, r.status.y.saturating_sub(t.y));
    if let Some(pk) = &s.picker {
        draw_picker(f, over, pk, p, &mut hits);
    }
    if let Some(l) = &s.list {
        if l.kind == crate::list::ListKind::Mention {
            // A small panel over the transcript's bottom, the input and
            // what is typed in it staying in view.
            let avail = r.input.y.saturating_sub(over.y);
            let n = l.visible().len().clamp(1, crate::mention::ROWS) as u16;
            let h = (n + 2 + u16::from(!l.filter.is_empty())).min(avail);
            let small = Rect::new(over.x, r.input.y - h, over.width, h);
            draw_list(f, small, l, p, &mut hits);
        } else {
            draw_list(f, over, l, p, &mut hits);
        }
    }
    if let Some(c) = &s.key_card {
        draw_key_card(f, over, c, p);
    }
    if let Some(c) = &s.deleg_card {
        draw_deleg_card(f, over, c, p);
    }
    if let Some(c) = &s.decide_card {
        draw_card_lines(f, over, c.lines_at(usize::from(over.width)), p);
    }
    if let Some(c) = &s.decision_pick {
        draw_card_lines(f, over, c.lines(), p);
    }
    if let Ok(mut hm) = s.hits.try_borrow_mut() {
        *hm = hits;
    }
}

/// The drawer's title line says how to hide it.
pub const DRAWER_HIDE_HINT: &str = "g hides this";
/// The drawer's title hint while it has the keys: how to give them back.
pub const DRAWER_FOCUS_HINT: &str = "Esc back to input";

/// The subagent rows the drawer's Context & Cost lists before `+N more`.
pub const DRAWER_SPEND_ROWS: usize = 6;

/// Under this many text rows the drawer drops its title and blank rows.
pub const SHORT_DRAWER_ROWS: usize = 8;

/// The drawer's rect: the right third from [`DRAWER_SIDE_COLS`], else
/// over the transcript; from under the header to above the status line.
pub fn drawer_rect(area: Rect, r: &Regions) -> Rect {
    let top = r.transcript.y;
    let bottom = r.status.y - 1;
    let h = bottom.saturating_sub(top);
    if area.width >= DRAWER_SIDE_COLS {
        let w = area.width / 3;
        Rect::new(area.right() - GUTTER - w, top, w, h)
    } else {
        Rect::new(r.transcript.x, top, r.transcript.width, h)
    }
}

/// The drawer's lines for `width` columns and `height` rows, and the
/// header or timeline step each line belongs to: a one-line summary, then
/// the sections, each a header `▾ TITLE (facts)` / `▸ TITLE (facts)` whose
/// facts are the whole section while it is closed.
pub(crate) fn drawer_lines(
    s: &PaneState,
    width: usize,
    height: usize,
    p: Pal,
) -> (Vec<Line<'static>>, Vec<Option<Stop>>) {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut owner: Vec<Option<Stop>> = Vec::new();
    let enforced = s.info.enforced;
    let blocked = blocked_count(s);
    let waiting = s.asks_open();
    let tools: Vec<&crate::pane::ToolRow> = s
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Tool(r) => Some(r),
            _ => None,
        })
        .collect();
    // Quiet transcript: the passing checks that folded into a step list
    // under the call they followed.
    let mut checks_after: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    if !s.rows_now() {
        for rows in crate::pane::quiet_folds(s) {
            let last = rows.iter().max().copied().unwrap_or(0);
            if let Some(Item::Tool(r)) = s.items.get(last) {
                let lines: Vec<String> = crate::pane::fold_checks(s, &rows)
                    .into_iter()
                    .filter_map(|n| match s.items.get(n) {
                        Some(Item::Note(_, t)) => Some(t.clone()),
                        _ => None,
                    })
                    .collect();
                if !lines.is_empty() {
                    checks_after.insert(r.call_id.clone(), lines);
                }
            }
        }
    }
    // Short (a 16-row terminal): no title row and no blank row, so the
    // sections start at once; the header's zone pill says the mode.
    let short = height < SHORT_DRAWER_ROWS;
    if !short {
        let mut head = vec![Span::styled("Governance", p.bold(TEXT))];
        let chip = zone_word(s, false, p);
        // How to put it away, where it fits beside the title and the mode.
        let hint = if s.drawer_focus {
            format!(" · {DRAWER_FOCUS_HINT}")
        } else {
            format!(" · {DRAWER_HIDE_HINT}")
        };
        if width_of(&head) + hint.width() + 1 + chip.content.width() <= width {
            head.push(Span::styled(hint, p.fg(MUTED)));
        }
        let gap = width.saturating_sub(width_of(&head) + chip.content.width());
        let mut first = head;
        first.push(Span::raw(" ".repeat(gap)));
        first.push(chip);
        out.push(Line::from(first));
    }
    // Nothing yet: `listening` and the closed headers.
    let empty = fresh(s) && tools.is_empty() && waiting == 0;
    let sum = if empty {
        vec![Span::styled("listening", p.fg(MUTED))]
    } else {
        // [`crate::pane::count_text`]'s rule: blocked always when
        // enforced, observed only once one happened.
        let mut v = vec![Span::styled(
            format!(
                "{} {}",
                s.recorded,
                if enforced { "checked" } else { "recorded" }
            ),
            p.fg(SECONDARY),
        )];
        if enforced || blocked > 0 {
            v.push(Span::styled(" · ", p.fg(MUTED)));
            v.push(Span::styled(
                format!("{blocked} blocked"),
                if blocked > 0 {
                    p.fg(DANGER)
                } else {
                    p.fg(MUTED)
                },
            ));
        }
        let floor = crate::pane::floor_blocks(s);
        if floor > 0 {
            v.push(Span::styled(" · ", p.fg(MUTED)));
            v.push(Span::styled(format!("{floor} floor"), p.fg(DANGER)));
        }
        v.extend([
            Span::styled(" · ", p.fg(MUTED)),
            Span::styled(
                format!("{waiting} waiting"),
                if waiting > 0 {
                    p.fg(WARNING)
                } else {
                    p.fg(MUTED)
                },
            ),
        ]);
        let notes = s.totals.notes.len();
        if notes > 0 {
            v.push(Span::styled(format!(" · notes kept {notes}"), p.fg(MUTED)));
        }
        v
    };
    out.push(Line::from(sum));
    if !short {
        out.push(Line::raw(""));
    }
    // A detail asked for (a member's answer, a recalled task, `/context`).
    if let Some((title, rows)) = &s.drawer_detail {
        out.push(Line::styled(
            crate::pane::fit_shown(title, width),
            p.fg(TEXT),
        ));
        for r in rows {
            for l in wrap_parts(&crate::pane::shown(r), width) {
                out.push(Line::styled(l, p.fg(MUTED)));
            }
        }
        out.push(Line::raw(""));
    }
    owner.resize(out.len(), None);

    let sections = s.gov_sections();
    let row_w = width.saturating_sub(2);
    let model = if s.totals.model.trim().is_empty() {
        govrun_tui::sanitize(&s.info.model)
    } else {
        govrun_tui::sanitize(&s.totals.model)
    };
    let spend = crate::pane::spend_text(s);
    // The context line past its bar: `82k of 200k · compacts at 60% · …`.
    let mut ctx_rest: Vec<String> = s
        .context_line
        .split(" · ")
        .skip(1)
        .map(str::to_string)
        .collect();
    // The meter's tokens as the status line says them.
    if let Some((tokens, _)) = s.context_shown() {
        match ctx_rest.first_mut() {
            Some(first) => *first = tokens,
            None => ctx_rest.push(tokens),
        }
    }
    let shown = s.shown_turn();
    for sec in &sections {
        let sec = *sec;
        // Notices open before the first turn too: the app's line comes
        // at start.
        let open = (!empty || sec == Sec::Notices) && s.sec_open(sec);
        let facts = match sec {
            // The count every screen gives (status line, exit line), then
            // what it leaves out: calls in flight or never run.
            Sec::Tools => {
                let running = tools.iter().filter(|r| r.verdict.is_none()).count();
                let not_run = tools
                    .iter()
                    .filter(|r| r.verdict.as_deref() == Some("not run") && !r.asked)
                    .count();
                let mut v = vec![s.recorded.to_string()];
                // Of those, the calls to an external (MCP) server.
                if s.recorded_external > 0 {
                    v.push(format!("{} external", s.recorded_external));
                }
                if running > 0 {
                    v.push(format!("{running} running"));
                }
                if not_run > 0 {
                    v.push(format!("{not_run} not run"));
                }
                v.join(" · ")
            }
            Sec::Timeline => match shown {
                Some((tl, browsing)) => crate::timeline::facts(tl, s.now(), enforced, browsing),
                None => "no turns yet".to_string(),
            },
            Sec::Agents => {
                let live = s.team.as_ref().map_or(0, |t| t.0.running());
                format!("{live} running")
            }
            Sec::Context => {
                let mut v = Vec::new();
                if !model.trim().is_empty() {
                    v.push(model.clone());
                }
                v.push(spend.clone());
                v.extend(ctx_rest.first().cloned());
                v.join(" · ")
            }
            Sec::Decisions => {
                let n = s.decisions.len();
                let mut v = vec![s.decision.clone().unwrap_or_else(|| "off".to_string())];
                if s.decision_review {
                    // Review on: this session's consultations and held
                    // steps say more than the call count.
                    let (asked, held) = s.decision_review_counts;
                    v.push(crate::REVIEW_ON.to_string());
                    v.push(format!("{asked} asked"));
                    v.push(format!("{held} held"));
                } else {
                    v.push(crate::pane::plural(n as u32, "call", "calls"));
                }
                v.join(" · ")
            }
            Sec::Egress => egress_facts(&s.egress),
            Sec::Inbox if waiting == 0 && !s.resolved.is_empty() => {
                format!("0 · {} answered", s.resolved.len())
            }
            Sec::Inbox => waiting.to_string(),
            Sec::Notices => s.notices.len().to_string(),
        };
        // The cursor's header: one highlight across the whole line.
        let selected = s.gov_at == Some(Stop::Header(sec));
        let (title, facts_style) = if selected {
            (crate::pane::highlight_lead(p), crate::pane::highlight(p))
        } else {
            (p.bold(TEXT), p.fg(SECONDARY))
        };
        let lead = if open {
            govrun_tui::glyph("▾ ", "v ")
        } else {
            govrun_tui::glyph("▸ ", "> ")
        };
        // The harness's agents are its sub-agents (`SUBAGENTS`): hosted,
        // the view's header counts its own; alone, the harness is the agent.
        let name = format!("{lead}{}", sec.title());
        // Whole facts drop from the end; none is cut mid-word.
        let room = width.saturating_sub(name.width() + 3);
        let facts = fit_facts(&facts, room);
        let mut head = vec![Span::styled(name, title)];
        if !facts.is_empty() {
            head.push(Span::styled(format!(" ({facts})"), facts_style));
        }
        out.push(Line::from(head));
        owner.push(Some(Stop::Header(sec)));
        if !open {
            continue;
        }
        let mut rows: Vec<Line<'static>> = Vec::new();
        let mut row_owner: Vec<Option<Stop>> = Vec::new();
        match sec {
            Sec::Tools => {
                // As many rows as fit beside the other headers; older ones
                // fold into `… N earlier`.
                let room = height
                    .saturating_sub(out.len() + (sections.len() - 1))
                    .max(2);
                let (skip, cut) = if tools.len() > room {
                    (tools.len() - (room - 1), true)
                } else {
                    (0, false)
                };
                if cut {
                    rows.push(Line::styled(
                        format!("  {} {skip} earlier", govrun_tui::glyph("…", "...")),
                        p.fg(MUTED),
                    ));
                }
                // The lead each MCP server's tools share (`browser_`): a
                // narrow row drops it, so `click` and `take_screenshot`
                // tell the rows apart.
                let leads = crate::pane::mcp_shared_leads(tools.iter().map(|r| r.tool.as_str()));
                for r in &tools[skip..] {
                    let wait = s.running.then(|| crate::pane::WaitCtx::of(s, p));
                    let at = s.call_stamp(&r.call_id);
                    let w = row_w.saturating_sub(stamp_cols(at, width));
                    let tag = s.rule_tags.get(&r.call_id).copied();
                    let lead = crate::pane::mcp_parts(&r.tool)
                        .and_then(|(server, _)| leads.get(&server))
                        .map(String::as_str);
                    let mut l =
                        crate::pane::tool_line_lead(r, tag, enforced, false, w, p, wait, lead);
                    l.spans.insert(0, Span::raw("  "));
                    rows.push(stamped(l, at, width, p));
                    for c in checks_after.get(&r.call_id).into_iter().flatten() {
                        rows.push(Line::styled(format!("    {c}"), p.fg(MUTED)));
                    }
                }
                if tools.is_empty() {
                    rows.push(Line::styled("  none yet", p.fg(MUTED)));
                }
            }
            Sec::Timeline => match shown {
                Some((tl, browsing)) => {
                    let look = crate::timeline::Look {
                        pal: p,
                        glyphs: !p.0 || s.info.mascot_mode == govrun_mascot::ColorMode::None,
                        enforced,
                    };
                    let (l, o) = crate::timeline::lines(
                        &crate::timeline::View {
                            tl,
                            now: s.now(),
                            selected: s.tl_sel,
                            expanded: &s.tl_open,
                            browsing,
                        },
                        width,
                        look,
                    );
                    rows.extend(l);
                    row_owner.extend(o.into_iter().map(|x| x.map(Stop::Step)));
                    for j in s.jobs.iter().flat_map(|j| crate::pane::job_rows(&j.0)) {
                        rows.push(Line::styled(
                            format!("  {}", crate::pane::fit_shown(&j, row_w)),
                            p.fg(MUTED),
                        ));
                    }
                }
                None => rows.push(Line::styled("  no turns yet", p.fg(MUTED))),
            },
            Sec::Agents => {
                let events = s.team.as_ref().map(|t| t.0.events()).unwrap_or_default();
                let from = events.len().saturating_sub(AGENT_EVENT_ROWS);
                for e in &events[from..] {
                    let at = chrono::DateTime::<chrono::Local>::from(e.at)
                        .format("%H:%M")
                        .to_string();
                    let w = row_w.saturating_sub(stamp_cols(&at, width));
                    rows.push(stamped(
                        Line::styled(
                            format!("  {}", fit(&team_event_line(&e.kind), w)),
                            p.fg(MUTED),
                        ),
                        &at,
                        width,
                        p,
                    ));
                }
                if let Some(l) = &s.plan_line {
                    rows.push(Line::styled(
                        format!("  {}", crate::pane::fit_shown(l, row_w)),
                        p.fg(SECONDARY),
                    ));
                }
                if rows.is_empty() {
                    rows.push(Line::styled("  none started yet", p.fg(MUTED)));
                }
            }
            Sec::Context => {
                let mut first = Vec::new();
                if !model.trim().is_empty() {
                    first.push(model.clone());
                }
                first.push(spend.clone());
                first.push(format!("turn {}", s.turn));
                first.push(cache_text(s));
                for (i, l) in wrap_parts(&first.join(" · "), row_w)
                    .into_iter()
                    .enumerate()
                {
                    let style = if i == 0 { p.fg(TEXT) } else { p.fg(SECONDARY) };
                    rows.push(Line::styled(format!("  {l}"), style));
                }
                // With subagents: the spend by agent, at most six of them
                // here (`/cost` lists every one).
                if s.totals.priced && s.team.as_ref().is_some_and(|t| t.0.children_count() > 0) {
                    for l in crate::pane::spend_breakdown_lines(s, Some(DRAWER_SPEND_ROWS)) {
                        rows.push(Line::styled(
                            format!("  {}", crate::pane::fit_shown(&l, row_w)),
                            p.fg(SECONDARY),
                        ));
                    }
                }
                // Under the total: what the figure is.
                if s.totals.priced && !s.totals.free {
                    for l in wrap_parts(govrun_tui::brand::SPEND_ESTIMATE_SHORT, row_w) {
                        rows.push(Line::styled(format!("  {l}"), p.fg(MUTED)));
                    }
                }
                // The session's goal (`/goal`) and where it stands.
                if let Some(g) = &s.goal_line {
                    for l in wrap_parts(g, row_w) {
                        rows.push(Line::styled(format!("  {l}"), p.fg(SECONDARY)));
                    }
                }
                // The context bar in place of `9k of 200k ·
                // compacts at 60%`, coloured by the same thresholds.
                let mut rest = ctx_rest.clone();
                if let Some(bar) = context_bar_span(s, p) {
                    if !rest.is_empty() {
                        rest.remove(0);
                    }
                    if rest.first().is_some_and(|x| x.starts_with("compacts at")) {
                        rest.remove(0);
                    }
                    rows.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(crate::pane::fit_shown(&bar.content, row_w), bar.style),
                    ]));
                }
                for l in wrap_parts(&rest.join(" · "), row_w)
                    .into_iter()
                    .filter(|l| !l.is_empty())
                {
                    rows.push(Line::styled(format!("  {l}"), p.fg(MUTED)));
                }
                // The last compaction note and how many came this turn: the
                // transcript does not show them (the audit keeps them all).
                if let Some(last) = &s.compaction_last {
                    let line = format!(
                        "compaction · last: {last} · {} this turn",
                        s.compaction_turn
                    );
                    for l in wrap_parts(&line, row_w) {
                        rows.push(Line::styled(format!("  {l}"), p.fg(MUTED)));
                    }
                }
                if let Some(l) = s.totals.savings.column_line() {
                    rows.push(Line::styled(
                        format!("  {}", crate::pane::fit_shown(&l, row_w)),
                        p.fg(SECONDARY),
                    ));
                }
                if let Some(l) = &s.limit_wait {
                    rows.push(Line::styled(
                        format!("  {}", crate::pane::fit_shown(l, row_w)),
                        p.fg(WARNING),
                    ));
                }
                if !s.children_waiting.is_empty() {
                    let l = govrun_core::limits::children_waiting_line(s.children_waiting.len());
                    rows.push(Line::styled(
                        format!("  {}", crate::pane::fit_shown(&l, row_w)),
                        p.fg(WARNING),
                    ));
                }
            }
            Sec::Decisions => {
                if s.decisions.is_empty() {
                    rows.push(Line::styled(
                        "  no decision calls yet · /decide test sends one",
                        p.fg(MUTED),
                    ));
                }
                for d in s.decisions.iter().rev() {
                    rows.push(Line::styled(
                        format!("  {}", crate::pane::fit_shown(&d.line(), row_w)),
                        p.fg(SECONDARY),
                    ));
                }
            }
            Sec::Egress => {
                // The destinations as recorded, the one seen last first.
                for r in s.egress.iter().rev().take(EGRESS_ROWS) {
                    rows.push(Line::styled(
                        format!("  {}", crate::pane::fit_shown(&egress_row(r), row_w)),
                        p.fg(SECONDARY),
                    ));
                }
                if s.egress.len() > EGRESS_ROWS {
                    rows.push(Line::styled(
                        format!("  +{} more", s.egress.len() - EGRESS_ROWS),
                        p.fg(MUTED),
                    ));
                }
                // What the list cannot hold.
                let local_mcp = s.mcp.as_ref().is_some_and(|m| m.local_running());
                if let Some(l) = egress_limit_line(s.shell_ran, local_mcp) {
                    for l in crate::pane::wrap(&l, row_w) {
                        rows.push(Line::styled(format!("  {l}"), p.fg(MUTED)));
                    }
                }
                // Each MCP server's host (pinned to that server alone).
                for r in s.mcp.as_ref().map(|m| m.rows()).unwrap_or_default() {
                    rows.push(Line::styled(
                        format!("  {}", crate::pane::fit_shown(&r, row_w)),
                        p.fg(SECONDARY),
                    ));
                }
            }
            Sec::Notices => {
                // Newest first, with the time each came.
                for n in s.notices.iter().rev() {
                    let w = row_w.saturating_sub(stamp_cols(&n.stamp, width));
                    rows.push(stamped(
                        Line::styled(
                            format!("  {}", crate::pane::fit_shown(&n.text, w)),
                            p.fg(MUTED),
                        ),
                        &n.stamp,
                        width,
                        p,
                    ));
                }
            }
            Sec::Inbox => {
                // Waiting first, then what was answered here, newest
                // first: `bash · ls · asked → blocked · you`.
                let waiting = s.ask.iter().chain(s.asks_waiting.iter().map(|(_, a)| a));
                for a in waiting {
                    let at = s.ask_stamps.get(&a.ask_id).map_or("", String::as_str);
                    let scored = a.decision.is_some();
                    let w = row_w
                        .saturating_sub(stamp_cols(at, width))
                        .saturating_sub(tag_cols(scored, p));
                    rows.push(stamped(
                        tagged(
                            format!("  {}", crate::pane::fit_shown(&ask_row(a), w)),
                            p.fg(WARNING),
                            scored,
                            p,
                        ),
                        at,
                        width,
                        p,
                    ));
                }
                for (i, r) in s.resolved.iter().enumerate().rev() {
                    let stop = Stop::Answer(i);
                    let open = s.answers_open.contains(&i);
                    let style = if s.gov_at == Some(stop) {
                        crate::pane::highlight(p)
                    } else if r.allowed {
                        p.fg(SECONDARY)
                    } else {
                        p.fg(MUTED)
                    };
                    let lead = if open {
                        govrun_tui::glyph("▾ ", "v ")
                    } else {
                        "  "
                    };
                    let at = s.resolved_stamps.get(i).map_or("", String::as_str);
                    let w = row_w
                        .saturating_sub(stamp_cols(at, width))
                        .saturating_sub(tag_cols(r.scored, p));
                    rows.push(stamped(
                        tagged(
                            format!("{lead}{}", crate::pane::fit_shown(&resolved_line(s, r), w)),
                            style,
                            r.scored,
                            p,
                        ),
                        at,
                        width,
                        p,
                    ));
                    row_owner.resize(rows.len() - 1, None);
                    row_owner.push(Some(stop));
                    // Opened: the rule that asked, under the entry.
                    if open {
                        for l in wrap_parts(&answer_rule(r), row_w.saturating_sub(2)) {
                            rows.push(Line::styled(format!("    {l}"), p.fg(MUTED)));
                            row_owner.push(Some(stop));
                        }
                    }
                }
                if rows.is_empty() {
                    rows.push(Line::styled("  nothing waiting", p.fg(MUTED)));
                }
            }
        }
        row_owner.resize(rows.len(), None);
        out.extend(rows);
        owner.extend(row_owner);
    }
    owner.resize(out.len(), None);
    (out, owner)
}

/// Governance rows carry their time from this many columns;
/// narrower, the time is the first thing to go.
pub const STAMP_MIN_COLS: usize = 30;

/// The columns a row gives its `HH:MM` stamp `at` in a column `width`
/// wide: the stamp and two spaces, or none (no stamp, or too narrow).
pub(crate) fn stamp_cols(at: &str, width: usize) -> usize {
    if at.is_empty() || width < STAMP_MIN_COLS {
        0
    } else {
        at.width() + 2
    }
}

/// `line` with `at` right-aligned in the muted tone at `width` (see
/// [`stamp_cols`]); the line's own style moves onto its spans.
pub(crate) fn stamped(line: Line<'static>, at: &str, width: usize, p: Pal) -> Line<'static> {
    if stamp_cols(at, width) == 0 {
        return line;
    }
    let base = line.style;
    let mut spans: Vec<Span<'static>> = line
        .spans
        .into_iter()
        .map(|mut sp| {
            sp.style = base.patch(sp.style);
            sp
        })
        .collect();
    let used = width_of(&spans);
    let pad = width.saturating_sub(used + at.width()).max(2);
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(at.to_string(), p.fg(MUTED)));
    Line::from(spans)
}

/// Most destinations the Egress section lists; the rest are counted.
const EGRESS_ROWS: usize = 6;

/// The Egress header's facts: `3 hosts`, or `none yet`.
fn egress_facts(egress: &[crate::pane::EgressRow]) -> String {
    let count = |local: bool| {
        let mut hosts: Vec<&str> = egress
            .iter()
            .filter(|r| r.local == local)
            .map(|r| r.host.as_str())
            .collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts.len() as u32
    };
    let (hosts, local) = (count(false), count(true));
    let local_word = format!("{local} local");
    match (hosts, local) {
        (0, 0) => "none yet".to_string(),
        (_, 0) => crate::pane::plural(hosts, "host", "hosts"),
        (0, _) => local_word,
        _ => format!(
            "{} · {local_word}",
            crate::pane::plural(hosts, "host", "hosts")
        ),
    }
}

/// One Egress row: `example.com:443 · named · 2 calls`.
fn egress_row(r: &crate::pane::EgressRow) -> String {
    let mut v = vec![format!("{}:{}", r.host, r.port)];
    if r.local {
        v.push("local".to_string());
    } else if r.named {
        v.push("named".to_string());
    }
    if r.count > 1 {
        v.push(format!("{} calls", r.count));
    }
    v.join(" · ")
}

/// The Egress section's one line on what it cannot see, when a shell
/// command ran or a local MCP server runs.
fn egress_limit_line(shell_ran: bool, local_mcp: bool) -> Option<String> {
    let who = match (shell_ran, local_mcp) {
        (true, true) => "a shell command or local MCP server",
        (true, false) => "a shell command",
        (false, true) => "a local MCP server",
        (false, false) => return None,
    };
    Some(format!(
        "lists hosts a call names; not what {who} reaches by itself"
    ))
}

/// `facts` (` · `-joined) in `width` columns: whole facts dropped from
/// the end, never one cut; empty when not even the first fits.
pub fn fit_facts(facts: &str, width: usize) -> String {
    let mut out = String::new();
    for part in facts.split(" · ") {
        let next = if out.is_empty() {
            part.to_string()
        } else {
            format!("{out} · {part}")
        };
        if next.width() > width {
            break;
        }
        out = next;
    }
    out
}

/// The columns the decision model's tag takes after a row's text (its
/// space and the tag), none when the call was not scored.
fn tag_cols(scored: bool, p: Pal) -> usize {
    if scored {
        1 + govrun_tui::theme::decision_tag(p.0).width()
    } else {
        0
    }
}

/// `text` in `style`, then the decision model's tag in amber when the
/// call was `scored` by it.
fn tagged(text: String, style: Style, scored: bool, p: Pal) -> Line<'static> {
    let mut spans = vec![Span::styled(text, style)];
    if scored {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            govrun_tui::theme::decision_tag(p.0),
            p.fg(govrun_tui::theme::AMBER),
        ));
    }
    Line::from(spans)
}

/// A waiting ask as the inbox shows it: `bash · ls`, the command the
/// strip and the row name (the shape only from an older agent).
pub fn ask_row(a: &govrun_agent::AskView) -> String {
    let tool = govrun_tui::sanitize(&a.tool);
    let sub = crate::pane::shown(&crate::pane::ask_subject(a));
    let sub = sub
        .strip_prefix(&format!("{tool} · "))
        .map(str::to_string)
        .unwrap_or(sub);
    // An MCP call: its label, its name not repeated.
    if let Some((label, sub)) = crate::pane::mcp_named(&a.tool, &sub) {
        let parts: Vec<String> = [
            Some(label),
            Some(sub),
            a.decision.as_ref().map(|d| crate::pane::shown(&d.text())),
        ]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect();
        return parts.join(" · ");
    }
    match &a.decision {
        // The decision model's reading, as the ask row shows it.
        Some(d) => format!("{tool} · {sub} · {}", crate::pane::shown(&d.text())),
        None => format!("{tool} · {sub}"),
    }
}

/// An answered ask as the inbox keeps it: `bash · ls · asked → blocked ·
/// you` (or `allowed by you`). The call's row gives the command once it settled.
pub fn resolved_line(s: &PaneState, r: &crate::pane::Resolved) -> String {
    let row = r.call.as_ref().and_then(|c| {
        s.items.iter().rev().find_map(|i| match i {
            Item::Tool(t) if t.call_id == *c => Some(t),
            _ => None,
        })
    });
    let subject = match row {
        Some(t) => crate::pane::tool_subject(t).0,
        None => {
            let sum = crate::pane::shown(&r.summary);
            sum.strip_prefix(&format!("{} · ", r.tool))
                .map(str::to_string)
                .unwrap_or(sum)
        }
    };
    // The model's question: the line the harness wrote when it was answered.
    if r.tool == govrun_agent::question::QUESTION_TOOL {
        return crate::pane::shown(&r.summary);
    }
    let tool = govrun_tui::sanitize(&r.tool);
    // A denial reads as every other row says it: `blocked · you`.
    let what = if r.allowed {
        "allowed by you"
    } else {
        "blocked · you"
    };
    // An MCP call: its label, its name not repeated.
    if let Some((label, subject)) = crate::pane::mcp_named(&r.tool, &subject) {
        return if subject.is_empty() {
            format!("{label} · asked → {what}")
        } else {
            format!("{label} · {subject} · asked → {what}")
        };
    }
    format!("{tool} · {subject} · asked → {what}")
}

/// The rule under an opened inbox entry: `rule 2: shell` (from the ask's
/// `policy rule 2: shell`), `rule app: …` for another source, or `no rule
/// named`.
pub fn answer_rule(r: &crate::pane::Resolved) -> String {
    let Some(rule) = r
        .rule
        .as_deref()
        .map(crate::pane::shown)
        .filter(|t| !t.trim().is_empty())
    else {
        return "no rule named".to_string();
    };
    let rule = rule.strip_prefix("policy ").unwrap_or(&rule);
    if rule.starts_with("rule ") {
        rule.to_string()
    } else {
        format!("rule {rule}")
    }
}

/// `cache 78%`: the agent's cache stats once a response came back, else
/// the pane's own count.
fn cache_text(s: &PaneState) -> String {
    if s.totals.cache_status.is_empty() {
        s.cache_pct()
            .map(|c| format!("cache {c}%"))
            .unwrap_or_else(|| "cache -".to_string())
    } else {
        s.totals.cache_status.clone()
    }
}

/// `text`'s ` · `-joined parts wrapped to `width`: a line breaks only
/// between parts, so no line starts with the separator (a part longer
/// than the width wraps on its own).
pub fn wrap_parts(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for part in text.split(" · ") {
        let add = if line.is_empty() {
            part.to_string()
        } else {
            format!("{line} · {part}")
        };
        if add.width() <= width {
            line = add;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        if part.width() <= width {
            line = part.to_string();
        } else {
            let mut pieces = crate::pane::wrap(part, width);
            line = pieces.pop().unwrap_or_default();
            out.extend(pieces);
        }
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// Team events the drawer's AGENTS section shows, at most.
pub const AGENT_EVENT_ROWS: usize = 8;

/// One team event as a drawer row.
pub fn team_event_line(k: &govrun_team::TeamEventKind) -> String {
    use govrun_team::TeamEventKind as K;
    let line = match k {
        K::Spawned { name, parent } => format!("{name} started by {parent}"),
        K::Finished { name, status } => format!(
            "{} {name} {}",
            crate::pane::member_glyph(*status),
            status.word()
        ),
        K::Mail { from, to } => format!("✉ {from} → {to}"),
        K::Board { key, by } => format!("▤ board {key} · {by}"),
        K::Handoff { from, to } => format!("› {from} hands off to {to}"),
        K::Lease { path, by } => format!("⚿ {by} leases {path}"),
    };
    crate::pane::shown(&line)
}

/// Draws the drawer and notes in `hits` its rect, how far it scrolls, its
/// first text row and height, and the header or step of each row (shown,
/// and all).
fn draw_drawer(
    f: &mut Frame,
    area: Rect,
    r: &Regions,
    s: &PaneState,
    p: Pal,
    hits: &mut crate::pane::Hits,
) {
    let rect = drawer_rect(area, r);
    let bg = p.bg(BG_CARD);
    // No frame (the input's is the one frame alone): the card's
    // background sets it off, and the padding keeps the frame's cells so
    // nothing inside moves.
    let block = Block::default().padding(Padding::new(2, 2, 1, 1)).style(bg);
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    let (lines, owner) = drawer_lines(s, inner.width as usize, inner.height as usize, p);
    let (shown, from, max, rows) = drawer_window(
        lines,
        s.drawer_scroll,
        inner.height as usize,
        inner.width as usize,
        p,
    );
    f.render_widget(Paragraph::new(shown).style(bg), inner);
    hits.drawer = Some(rect);
    hits.drawer_max = max;
    hits.drawer_top = inner.y;
    hits.drawer_height = rows;
    hits.drawer_rows = owner[from..].iter().take(rows).copied().collect();
    hits.drawer_all = owner;
}

/// The drawer's lines on screen for `height` rows scrolled `scroll` down:
/// when they do not all fit, the last row says `… N more` until the view
/// reaches the end. Returns the rows, the first line shown, how
/// far it scrolls and how many body lines show.
pub(crate) fn drawer_window(
    lines: Vec<Line<'static>>,
    scroll: usize,
    height: usize,
    width: usize,
    p: Pal,
) -> (Vec<Line<'static>>, usize, usize, usize) {
    // Scrolled to the end, every row shows and the last line is the
    // drawer's own; above the end the last row says `… N more`.
    let max = lines.len().saturating_sub(height);
    let from = scroll.min(max);
    if from == max || height < 2 {
        let rows = height.min(lines.len() - from);
        return (lines[from..from + rows].to_vec(), from, max, rows);
    }
    let rows = height - 1;
    let below = lines.len() - from - rows;
    let mut out = lines[from..from + rows].to_vec();
    out.push(Line::styled(
        fit(
            &format!("{} {below} more", govrun_tui::glyph("…", "...")),
            width,
        ),
        p.fg(MUTED),
    ));
    (out, from, max, rows)
}

/// The keys overlay's rect in `t`: sized to its rows (borders and one
/// column of padding each side), centred, never larger than `t`.
pub fn keys_rect(t: Rect, shift_enter: bool, hosted: bool) -> Rect {
    keys_rect_for(t, shift_enter, hosted, false)
}

/// [`keys_rect`] with the app line for `connected`.
fn keys_rect_for(t: Rect, shift_enter: bool, hosted: bool, connected: bool) -> Rect {
    let rows = keys_lines(
        shift_enter,
        hosted,
        connected,
        usize::MAX,
        0,
        usize::MAX,
        Pal(false),
    );
    let text_w = rows.iter().map(|l| l.width()).max().unwrap_or(0) as u16;
    let w = (text_w + 4).min(t.width);
    let h = (rows.len() as u16 + 2).min(t.height);
    Rect::new(t.x + (t.width - w) / 2, t.y + (t.height - h) / 2, w, h)
}

/// The keys overlay's lines for `width` columns and `height` rows,
/// scrolled `scroll` rows: `KEYS`, then the keys, a blank row after the
/// first six, and the app's state (`app  connected` or `app  standalone ·
/// no app`, the header no longer says it); when they do not all fit, the
/// last row says `… N more`.
pub(crate) fn keys_lines(
    shift_enter: bool,
    hosted: bool,
    connected: bool,
    height: usize,
    scroll: usize,
    width: usize,
    p: Pal,
) -> Vec<Line<'static>> {
    let keys = keys_rows(shift_enter, hosted);
    let key_w = keys.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
    let row = |k: &str, what: &str| {
        let pad = " ".repeat(key_w.saturating_sub(k.width()));
        Line::from(vec![
            Span::styled(format!("{k}{pad}  "), p.bold(TEXT)),
            Span::styled(what.to_string(), p.fg(MUTED)),
        ])
    };
    let mut rows: Vec<Line<'static>> = Vec::new();
    for (i, (k, what)) in keys.iter().enumerate() {
        if i == KEYS_FIRST.len() {
            rows.push(Line::raw(""));
        }
        // A long line (`/decide`'s) wraps under its own text, so the box
        // stays sized to the other rows.
        let parts = wrap_parts(what, KEYS_TEXT_MAX);
        for (n, part) in parts.iter().enumerate() {
            rows.push(row(if n == 0 { k } else { "" }, part));
        }
    }
    rows.push(Line::raw(""));
    rows.push(row("app", if connected { "connected" } else { STANDALONE }));
    let mut out = vec![Line::styled("Keys", p.bold(TEXT))];
    let room = height.saturating_sub(1);
    if rows.len() <= room {
        out.append(&mut rows);
        return out;
    }
    let body = room.saturating_sub(1);
    let from = scroll.min(rows.len() - body);
    let below = rows.len() - from - body;
    out.extend(rows.drain(from..from + body));
    let marker = if below > 0 {
        format!(
            "{} {below} more · {} scroll",
            govrun_tui::glyph("…", "..."),
            govrun_tui::glyph("↑/↓", "up/down")
        )
    } else {
        format!(
            "{} {from} above · {} scroll",
            govrun_tui::glyph("…", "..."),
            govrun_tui::glyph("↑/↓", "up/down")
        )
    };
    out.push(Line::styled(fit(&marker, width), p.fg(MUTED)));
    out
}

/// The keys overlay: an opaque, bordered panel in the transcript's
/// middle, scrolled when the screen is short.
fn draw_keys(f: &mut Frame, t: Rect, p: Pal, s: &PaneState) {
    let (shift_enter, hosted, connected, scroll) = (
        s.info.shift_enter,
        s.info.hosted,
        s.info.connected,
        s.keys_scroll,
    );
    let rect = keys_rect_for(t, shift_enter, hosted, connected);
    let bg = p.bg(BG_CARD);
    let block = govrun_tui::rounded(Block::default().borders(Borders::ALL))
        .border_style(p.fg(BORDER))
        .padding(Padding::horizontal(1))
        .style(bg);
    let inner = block.inner(rect);
    let lines = keys_lines(
        shift_enter,
        hosted,
        connected,
        inner.height as usize,
        scroll,
        inner.width as usize,
        p,
    );
    f.render_widget(Clear, rect);
    f.render_widget(Paragraph::new(lines).style(bg).block(block), rect);
}

/// A list's footer keys: exactly the ones that act on it.
pub fn list_hints(l: &crate::list::ListOverlay) -> &'static [(&'static str, &'static str)] {
    use crate::list::ListKind;
    match (&l.kind, l.filterable) {
        (ListKind::Model { .. }, _) => &[
            ("↑/↓ ←/→", "choose"),
            ("type", "filter"),
            ("Enter", "pick"),
            ("Esc", "close"),
        ],
        (ListKind::Mention, _) => &[
            ("↑/↓", "choose"),
            ("type", "filter"),
            ("Tab", "insert"),
            ("Esc", "close"),
        ],
        (ListKind::Agents, _) => &[
            ("↑/↓ j/k", "choose"),
            ("Enter", "answer"),
            ("x", "stop"),
            ("Esc", "close"),
        ],
        (ListKind::Notes, _) => &[
            ("↑/↓ j/k", "choose"),
            ("Enter", "show"),
            ("x", "clear"),
            ("Esc", "close"),
        ],
        (ListKind::Learn, _) => &[
            ("↑/↓ j/k", "choose"),
            ("Enter", "select"),
            ("a", "apply"),
            ("Esc", "close"),
        ],
        (ListKind::Memory, _) => &[
            ("↑/↓ j/k", "choose"),
            ("Enter", "show"),
            ("x", "forget"),
            ("Esc", "close"),
        ],
        (_, true) => &[
            ("↑/↓", "choose"),
            ("type", "filter"),
            ("Enter", "pick"),
            ("Esc", "close"),
        ],
        (_, false) => &[("↑/↓ j/k", "choose"), ("Enter", "pick"), ("Esc", "close")],
    }
}

/// The lines of a list overlay for `width` columns and `height` rows: its
/// title, the filter line when one is set, then a window of rows that
/// keeps the selection in view.
#[cfg(test)]
pub(crate) fn list_lines(
    l: &crate::list::ListOverlay,
    width: usize,
    height: usize,
    p: Pal,
) -> Vec<Line<'static>> {
    list_lines_owned(l, width, height, p).0
}

/// [`list_lines`] with, for each line, the index into the list's `rows`
/// it draws (`None` for the title, the filter line, headers and blanks),
/// for the mouse.
pub(crate) fn list_lines_owned(
    l: &crate::list::ListOverlay,
    width: usize,
    height: usize,
    p: Pal,
) -> (Vec<Line<'static>>, Vec<Option<usize>>) {
    // The footer (the model list's price note) is drawn at the bottom
    // whatever the scroll, wrapped to the width, after a blank row, when
    // the rect leaves room for it and at least one row.
    let foot: Vec<String> = l
        .footer
        .iter()
        .flat_map(|f| crate::pane::wrap(f, width.max(20)))
        .collect();
    // `/prices`'s table yields to its choices: drawn only when every row
    // fits as well (each row says what it changes).
    let keep = if l.kind == crate::list::ListKind::PricesApply {
        l.rows.len() + 2
    } else {
        3
    };
    let reserve = if !foot.is_empty() && height >= foot.len() + 1 + keep {
        foot.len() + 1
    } else {
        0
    };
    let height = height - reserve;
    let mut owner: Vec<Option<usize>> = Vec::new();
    let mut out = vec![Line::styled(fit(&l.title, width), p.fg(MUTED))];
    if !l.filter.is_empty() {
        let (n, all) = l.count();
        out.push(Line::styled(
            fit(&format!("filter: {} · {n} of {all}", l.filter), width),
            p.fg(TEXT),
        ));
    }
    out.push(Line::raw(""));
    // A short rect keeps at least one row: the blank goes first, then the
    // title, then the filter line.
    if height < out.len() + 1 {
        out.pop();
    }
    if height < out.len() + 1 && !out.is_empty() {
        out.remove(0);
    }
    if height < out.len() + 1 {
        out.clear();
    }
    let shown = l.visible();
    let room = height.saturating_sub(out.len()).max(1);
    let at = shown.iter().position(|i| *i == l.at).unwrap_or(0);
    let start = at
        .saturating_sub(room.saturating_sub(1))
        .min(shown.len().saturating_sub(room));
    let key_w = shown
        .iter()
        .filter(|i| !l.rows[**i].header)
        .map(|i| l.rows[*i].label.width())
        .max()
        .unwrap_or(0)
        .min(width / 2);
    if shown.is_empty() {
        out.push(Line::styled("  nothing matches", p.fg(MUTED)));
    }
    for &i in shown.iter().skip(start).take(room) {
        let r = &l.rows[i];
        // Every line before this row's belongs to no row.
        owner.resize(out.len(), None);
        owner.push((!r.header).then_some(i));
        if r.header {
            out.push(Line::styled(fit(&r.label, width), p.bold(SECONDARY)));
            continue;
        }
        let selected = i == l.at;
        let lead = if selected {
            govrun_tui::glyph("▸ ", "> ")
        } else {
            "  "
        };
        let mark = if r.marked {
            govrun_tui::glyph(" ●", " *")
        } else {
            ""
        };
        // Padded by display width, so wide characters keep the columns.
        let pad = " ".repeat(key_w.saturating_sub(r.label.width()));
        let text = fit(&format!("{lead}{}{pad}  {}{mark}", r.label, r.note), width);
        if selected {
            // The band across the row, the marker bold.
            // `select_row` restyles every span; a disabled row's words
            // are then set back to muted, still on the band.
            let mut spans = lead_spans(&text);
            crate::pane::select_row(&mut spans, width, p);
            if p.0 && !r.enabled {
                spans[1].style = spans[1].style.patch(p.fg(MUTED));
            }
            out.push(Line::from(spans));
            continue;
        }
        let style = if r.enabled { p.fg(TEXT) } else { p.fg(MUTED) };
        out.push(Line::styled(text, style));
    }
    if reserve > 0 {
        while out.len() < height + 1 {
            out.push(Line::raw(""));
        }
        out.extend(
            foot.iter()
                .map(|f| Line::styled(fit(f, width), p.fg(MUTED))),
        );
    }
    owner.resize(out.len(), None);
    (out, owner)
}

/// A selected row's text as its marker (`▸ `, the first two characters)
/// and the rest, split on character boundaries: a cut row (`▸…`) never
/// splits inside a character.
fn lead_spans(text: &str) -> Vec<Span<'static>> {
    let cut = text.char_indices().nth(2).map_or(text.len(), |(i, _)| i);
    vec![
        Span::raw(text[..cut].to_string()),
        Span::raw(text[cut..].to_string()),
    ]
}

/// The fewest palette rows kept beside the first screen.
const PALETTE_MIN_ROWS: usize = 16;

/// The palette's lines with `/help`'s first screen above its groups.
/// Once a filter is typed, or when the whole screen would
/// leave fewer than [`PALETTE_MIN_ROWS`] rows for the palette, it
/// collapses to its starred rows. Other lists draw as [`list_lines_owned`].
pub(crate) fn palette_with_first_screen(
    l: &crate::list::ListOverlay,
    width: usize,
    height: usize,
    p: Pal,
) -> (Vec<Line<'static>>, Vec<Option<usize>>) {
    if l.kind != crate::list::ListKind::Palette {
        return list_lines_owned(l, width, height, p);
    }
    let mut screen = crate::help_screen::first_screen(width, !l.filter.is_empty());
    if screen.len() + 1 + PALETTE_MIN_ROWS + 2 > height {
        screen = crate::help_screen::first_screen(width, true);
    }
    if screen.len() + 1 + 6 + 2 > height {
        return list_lines_owned(l, width, height, p);
    }
    let (rest, rest_owner) = list_lines_owned(l, width, height - screen.len() - 1, p);
    let mut lines: Vec<Line<'static>> = screen
        .iter()
        .map(|s| crate::pane::help_line(s, 0, p))
        .collect();
    lines.push(Line::raw(""));
    let mut owner: Vec<Option<usize>> = vec![None; lines.len()];
    lines.extend(rest);
    owner.extend(rest_owner);
    (lines, owner)
}

/// A list overlay over the transcript.
fn draw_list(
    f: &mut Frame,
    t: Rect,
    l: &crate::list::ListOverlay,
    p: Pal,
    hits: &mut crate::pane::Hits,
) {
    let bg = p.bg(BG_CARD);
    f.render_widget(Clear, t);
    let (lines, owner) = palette_with_first_screen(l, t.width as usize, t.height as usize, p);
    hits.list = Some(t);
    hits.list_rows = owner;
    f.render_widget(Paragraph::new(lines).style(bg), t);
}

/// The "key needed" card over the transcript (or over the setup card):
/// its title, the model, the masked field, and the shell line. The text
/// typed is never drawn, only one mask character per character.
pub fn draw_key_card(f: &mut Frame, t: Rect, c: &crate::keycard::KeyCard, p: Pal) {
    use crate::keycard::CardLine;
    f.render_widget(Clear, t);
    let w = t.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor = None;
    for l in c.lines() {
        lines.push(match l {
            CardLine::Title(s) => Line::styled(fit(&s, w), p.bold(TEXT)),
            CardLine::Model(s) => Line::styled(fit(&s, w), p.fg(SECONDARY)),
            CardLine::Blank => Line::raw(""),
            CardLine::Field { label, mask } => {
                let lead = govrun_tui::glyph("▸ ", "> ");
                let head = format!("{lead}{label}: ");
                // A long key shows its last characters, the cursor after.
                let room = w.saturating_sub(head.width() + 1);
                let n = mask.chars().count();
                let shown: String = mask.chars().skip(n.saturating_sub(room)).collect();
                cursor = Some((
                    t.x + (head.width() + shown.width()).min(w.saturating_sub(1)) as u16,
                    t.y + lines.len() as u16,
                ));
                Line::from(vec![
                    Span::styled(fit(&head, w), p.bold(ACCENT)),
                    Span::styled(shown, p.fg(TEXT)),
                ])
            }
            CardLine::Muted(s) => Line::styled(fit(&s, w), p.fg(MUTED)),
            CardLine::Warning(s) => Line::styled(fit(&format!("! {s}"), w), p.fg(WARNING)),
            CardLine::Command(s) => Line::styled(fit(&format!("  {s}"), w), p.fg(TEXT)),
        });
    }
    f.render_widget(Paragraph::new(lines).style(p.bg(BG_CARD)), t);
    if let Some((x, y)) = cursor.filter(|(_, y)| *y < t.y + t.height) {
        f.set_cursor_position((x, y));
    }
}

/// The delegation card over the transcript: what the decision model may
/// do with asks. The choice rows, the confidence, the exclusions (the
/// fixed ones muted), and how a missing answer is treated.
pub fn draw_deleg_card(f: &mut Frame, t: Rect, c: &crate::delegcard::DelegationCard, p: Pal) {
    draw_card_lines(f, t, c.lines(), p);
}

/// A card's lines over the transcript, drawn the way the delegation card
/// draws them (the `/decide` card too).
pub fn draw_card_lines(f: &mut Frame, t: Rect, card: Vec<crate::delegcard::DelegLine>, p: Pal) {
    use crate::delegcard::DelegLine;
    f.render_widget(Clear, t);
    let w = t.width as usize;
    let lead = |focused: bool| {
        if focused {
            govrun_tui::glyph("▸ ", "> ")
        } else {
            "  "
        }
    };
    let mut lines: Vec<Line> = Vec::new();
    for l in card {
        match l {
            DelegLine::Title(s) => lines.push(Line::styled(fit(&s, w), p.bold(TEXT))),
            DelegLine::Model(s) => lines.push(Line::styled(fit(&s, w), p.fg(SECONDARY))),
            DelegLine::Blank => lines.push(Line::raw("")),
            DelegLine::Choice {
                text,
                chosen,
                focused,
                muted,
            } => {
                let mark = if chosen {
                    govrun_tui::glyph("(•) ", "(*) ")
                } else {
                    "( ) "
                };
                let style = if muted {
                    p.fg(MUTED)
                } else if focused {
                    p.bold(ACCENT)
                } else {
                    p.fg(TEXT)
                };
                lines.push(Line::styled(
                    fit(&format!("{}{mark}{text}", lead(focused)), w),
                    style,
                ));
            }
            DelegLine::Value {
                label,
                value,
                focused,
            } => {
                let head = format!("{}{label:<12}", lead(focused));
                let room = w.saturating_sub(head.width());
                let n = value.chars().count();
                // A long list shows its end, where the typing is.
                let shown: String = if value.width() > room {
                    value.chars().skip(n.saturating_sub(room)).collect()
                } else {
                    value
                };
                lines.push(Line::from(vec![
                    Span::styled(head, if focused { p.bold(ACCENT) } else { p.fg(TEXT) }),
                    Span::styled(shown, p.fg(TEXT)),
                ]));
            }
            DelegLine::Muted(s) => {
                for part in wrap_parts(&s, w.saturating_sub(2).max(1)) {
                    lines.push(Line::styled(format!("  {part}"), p.fg(MUTED)));
                }
            }
            DelegLine::Warning(s) => {
                for part in wrap_parts(&format!("! {s}"), w.saturating_sub(2).max(1)) {
                    lines.push(Line::styled(format!("  {part}"), p.fg(WARNING)));
                }
            }
            DelegLine::Row { text, focused } => lines.push(Line::styled(
                fit(&format!("{}{text}", lead(focused)), w),
                if focused { p.bold(ACCENT) } else { p.fg(TEXT) },
            )),
            DelegLine::Sub(s) => {
                lines.push(Line::styled(fit(&format!("      {s}"), w), p.fg(MUTED)))
            }
        }
    }
    f.render_widget(Paragraph::new(lines).style(p.bg(BG_CARD)), t);
}

/// The setup screen with the "key needed" card over its body (after the
/// setup card saved a choice whose key is not set), its keys on the
/// footer row.
pub fn render_setup_key_card(
    f: &mut Frame,
    area: Rect,
    card: &crate::setup::SetupCard,
    key: &crate::keycard::KeyCard,
    v: &SetupView,
) {
    render_setup(f, area, card, v);
    let p = Pal(v.color);
    let r = regions_for(area, false, 1, !v.hosted);
    let body = Rect::new(
        area.x + GUTTER,
        r.transcript.y,
        area.width.saturating_sub(2 * GUTTER),
        r.footer.y.saturating_sub(r.transcript.y),
    );
    draw_key_card(f, body, key, p);
    let mut spans = Vec::new();
    for (i, (k, what)) in key.hints().iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(HINT_GAP));
        }
        spans.push(Span::styled(key_text(k), p.bold(TEXT)));
        spans.push(Span::styled(format!(" {what}"), p.fg(MUTED)));
    }
    let foot = Rect::new(
        r.footer.x + GUTTER,
        r.footer.y,
        r.footer.width.saturating_sub(2 * GUTTER),
        r.footer.height,
    );
    f.render_widget(Clear, foot);
    f.render_widget(Paragraph::new(Line::from(spans)), foot);
}

/// `/model`'s picker over the transcript.
fn draw_picker(
    f: &mut Frame,
    t: Rect,
    pk: &crate::pane::Picker,
    p: Pal,
    hits: &mut crate::pane::Hits,
) {
    let bg = p.bg(BG_CARD);
    f.render_widget(Clear, t);
    let id_w = pk.rows.iter().map(|r| r.id.width()).max().unwrap_or(0);
    // A short rect drops the blank row, then the title, so a model row
    // is always drawn.
    let mut lines = Vec::new();
    if t.height >= 3 {
        lines.push(Line::styled(
            "pick a model · provider, window, $ per million tokens in / out",
            p.fg(MUTED),
        ));
    }
    if t.height >= 4 {
        lines.push(Line::raw(""));
    }
    let room = (t.height as usize).saturating_sub(lines.len());
    let start = pk
        .at
        .saturating_sub(room.saturating_sub(1))
        .min(pk.rows.len().saturating_sub(room));
    // Whatever title and blank rows remain belong to no model.
    let mut owner: Vec<Option<usize>> = vec![None; lines.len()];
    for (i, row) in pk.rows.iter().enumerate().skip(start).take(room) {
        owner.push(Some(i));
        let on = i == pk.at && row.runnable;
        let lead = if on {
            govrun_tui::glyph("▸ ", "> ")
        } else {
            "  "
        };
        let text = fit(&format!("{lead}{}", row.line(id_w)), t.width as usize);
        if on {
            let mut spans = lead_spans(&text);
            crate::pane::select_row(&mut spans, t.width as usize, p);
            lines.push(Line::from(spans));
            continue;
        }
        let style = if row.runnable {
            p.fg(TEXT)
        } else {
            p.fg(MUTED)
        };
        lines.push(Line::styled(text, style));
    }
    hits.picker = Some(t);
    hits.picker_rows = owner;
    f.render_widget(Paragraph::new(lines).style(bg), t);
}

/// What the setup screen shows besides the card.
#[derive(Debug, Clone)]
pub struct SetupView {
    pub version: String,
    pub color: bool,
    pub mode: govrun_mascot::ColorMode,
    pub mascot: bool,
    pub connected: bool,
    /// The app's runtime file exists (see [`crate::pane::PaneInfo`]).
    pub app_installed: bool,
    /// An app address is configured (see [`crate::pane::PaneInfo`]).
    pub app_configured: bool,
    /// The bot's animation tick (0: still).
    pub tick: u32,
    /// Holds setup animation at its first frame.
    pub reduced_motion: bool,
    /// The terminal reports 16 colours.
    pub colors16: bool,
    /// What the terminal shows (see [`crate::pane::PaneInfo::caps`]).
    pub caps: Option<govrun_tui::TermCaps>,
    /// Hosted in the view's tile: no header bar (the view's header and the
    /// tile's title carry the name).
    pub hosted: bool,
}

/// The setup card's lines at `width`: the intro (wrapped), the three
/// rows, then the waiting or error line.
pub(crate) fn setup_lines(
    card: &crate::setup::SetupCard,
    width: usize,
    p: Pal,
) -> Vec<Line<'static>> {
    setup_lines_rows(card, width, SETUP_MODEL_ROWS, p)
}

/// [`setup_lines`] within `budget` rows: the model window shrinks (down to
/// the selection and its count) so the warnings, the error and the
/// waiting line below it stay on screen.
pub(crate) fn setup_lines_fit(
    card: &crate::setup::SetupCard,
    width: usize,
    budget: usize,
    p: Pal,
) -> Vec<Line<'static>> {
    let full = setup_lines_rows(card, width, SETUP_MODEL_ROWS, p);
    let over = full.len().saturating_sub(budget);
    if over == 0 {
        return full;
    }
    // Shrink from the rows actually drawn (a short list is not 8 rows).
    let drawn = SETUP_MODEL_ROWS.min(card.shown_models().len().max(1));
    let rows = drawn.saturating_sub(over).max(1);
    setup_lines_rows(card, width, rows, p)
}

fn setup_lines_rows(
    card: &crate::setup::SetupCard,
    width: usize,
    model_rows: usize,
    p: Pal,
) -> Vec<Line<'static>> {
    use crate::setup::Field;
    // A resume whose model cannot run says so in place of the note.
    let mut out: Vec<Line<'static>> = match &card.resuming {
        Some(r) => crate::pane::wrap(r, width.max(20))
            .into_iter()
            .map(|l| Line::styled(l, p.fg(WARNING)))
            .collect(),
        None => crate::pane::wrap(govrun_tui::brand::SETUP_NOTE, width.max(20))
            .into_iter()
            .map(|l| Line::styled(l, p.fg(MUTED)))
            .collect(),
    };
    out.push(Line::raw(""));
    out.extend(setup_provider_chips(card, width, p));
    for (field, name, value, note) in card.rows() {
        let focused = card.field == field;
        let mut spans = vec![
            Span::styled(
                if focused {
                    govrun_tui::glyph("› ", "> ")
                } else {
                    "  "
                },
                p.fg(TEXT),
            ),
            Span::styled(format!("{name:<10}"), p.fg(MUTED)),
            Span::styled(value, if focused { p.fg(TEXT) } else { p.fg(SECONDARY) }),
        ];
        if !note.is_empty() {
            let style = match (field, card.key_found) {
                (Field::Key, true) => p.fg(SUCCESS),
                (Field::Key, false) => p.fg(WARNING),
                _ => p.fg(MUTED),
            };
            spans.push(Span::styled(format!("   {note}"), style));
        }
        out.push(Line::from(spans));
        if focused && field == Field::Model {
            out.extend(setup_model_window(card, model_rows, p));
        }
    }
    for w in &card.warnings {
        out.push(Line::styled(format!("  ! {w}"), p.fg(WARNING)));
    }
    if let Some(e) = &card.error {
        out.push(Line::raw(""));
        out.push(Line::styled(e.clone(), p.fg(DANGER)));
    } else if let Some(saved) = &card.saved {
        out.push(Line::raw(""));
        out.push(Line::styled(saved.clone(), p.fg(SUCCESS)));
    } else if card.waiting_for_key && !card.ready() {
        out.push(Line::raw(""));
        out.push(Line::styled(card.waiting_line(), p.fg(WARNING)));
    }
    if card.ctrl_c_armed() {
        out.push(Line::raw(""));
        out.push(Line::styled(crate::pane::CTRL_C_HINT, p.fg(MUTED)));
    }
    out
}

/// Below this width the provider row shows one chip and its place
/// (`[Anthropic]  ‹ 1 of 16 ›`) instead of every chip.
pub const SETUP_CHIPS_MIN_WIDTH: usize = 70;
/// Where the provider chips start: after `› ` and the `provider` label.
const SETUP_CHIP_INDENT: usize = 12;
/// The space between two chips.
const SETUP_CHIP_GAP: usize = 3;

/// The provider row: every family of
/// [`crate::choices::setup_families`] as chips that wrap under the label,
/// the chosen one bracketed and the cursor `▸` when it rests elsewhere;
/// under [`SETUP_CHIPS_MIN_WIDTH`] only the cursor's chip with its place.
/// Focused, the cursor's key note, model count and build word follow.
pub(crate) fn setup_provider_chips(
    card: &crate::setup::SetupCard,
    width: usize,
    p: Pal,
) -> Vec<Line<'static>> {
    let focused = card.field == crate::setup::Field::Provider;
    let fams = crate::choices::setup_families();
    let chosen = card.chosen_family();
    let label = || -> Vec<Span<'static>> {
        vec![
            Span::styled(
                if focused {
                    govrun_tui::glyph("› ", "> ")
                } else {
                    "  "
                },
                p.fg(TEXT),
            ),
            Span::styled(format!("{:<10}", "provider"), p.fg(MUTED)),
        ]
    };
    let chip = |i: usize| -> Span<'static> {
        let f = &fams[i];
        let at = focused && i == card.prov_at;
        let text = if chosen == Some(i) {
            format!("[{}]", f.label)
        } else if at {
            format!("{}{}", govrun_tui::glyph("▸", ">"), f.label)
        } else {
            f.label.to_string()
        };
        let style = if chosen == Some(i) || at {
            p.fg(TEXT)
        } else if f.runnable {
            p.fg(SECONDARY)
        } else {
            p.fg(MUTED)
        };
        Span::styled(text, style)
    };
    let mut out = Vec::new();
    if fams.is_empty() {
        out.push(Line::from(label()));
    } else if width < SETUP_CHIPS_MIN_WIDTH {
        let at = if focused {
            card.prov_at
        } else {
            chosen.unwrap_or(card.prov_at)
        }
        .min(fams.len() - 1);
        let mut spans = label();
        spans.push(chip(at));
        spans.push(Span::styled(
            format!("  ‹ {} of {} ›", at + 1, fams.len()),
            p.fg(MUTED),
        ));
        out.push(Line::from(spans));
    } else {
        let room = width.saturating_sub(SETUP_CHIP_INDENT).max(1);
        let mut spans = label();
        let mut used = 0usize;
        for (i, fam) in fams.iter().enumerate() {
            let c = chip(i);
            // Reserve the bracket columns for every chip, marked or not,
            // so the wrap points never depend on the choice.
            let w = c.content.width().max(fam.label.width() + 2);
            if used > 0 && used + SETUP_CHIP_GAP + w > room {
                let indent = vec![Span::raw(" ".repeat(SETUP_CHIP_INDENT))];
                out.push(Line::from(std::mem::replace(&mut spans, indent)));
                used = 0;
            }
            if used > 0 {
                spans.push(Span::raw(" ".repeat(SETUP_CHIP_GAP)));
                used += SETUP_CHIP_GAP;
            }
            spans.push(c);
            used += w;
        }
        out.push(Line::from(spans));
    }
    if focused && !card.prov_note.is_empty() {
        let indent = " ".repeat(SETUP_CHIP_INDENT);
        out.push(Line::styled(
            fit(&format!("{indent}{}", card.prov_note), width.max(1)),
            p.fg(MUTED),
        ));
    }
    out
}

/// Rows of the model list under the focused model row.
pub const SETUP_MODEL_ROWS: usize = 8;

/// The focused model row's list: up to [`SETUP_MODEL_ROWS`] of the
/// provider's models (filtered by what was typed) scrolled to keep the
/// selection `▸` in view, then `3/12 · type to filter`.
pub(crate) fn setup_model_window(
    card: &crate::setup::SetupCard,
    rows: usize,
    p: Pal,
) -> Vec<Line<'static>> {
    let shown = card.shown_models();
    let mut out = Vec::new();
    if shown.is_empty() {
        out.push(Line::styled(
            "      no catalog model matches · Enter uses the name as typed",
            p.fg(MUTED),
        ));
        return out;
    }
    let at = card.model.min(shown.len() - 1);
    let start = at
        .saturating_sub(rows - 1)
        .min(shown.len().saturating_sub(rows));
    for (i, m) in shown.iter().enumerate().skip(start).take(rows) {
        let on = i == at;
        out.push(Line::from(vec![
            Span::styled(
                if on {
                    govrun_tui::glyph("    ▸ ", "    > ")
                } else {
                    "      "
                },
                p.fg(TEXT),
            ),
            Span::styled(m.clone(), if on { p.fg(TEXT) } else { p.fg(SECONDARY) }),
        ]));
    }
    let filter = if card.typed_model.is_empty() {
        "type to filter".to_string()
    } else {
        format!("filter: {}", card.typed_model)
    };
    out.push(Line::styled(
        format!("      {}/{} · {filter}", at + 1, shown.len()),
        p.fg(MUTED),
    ));
    out
}

/// The setup screen's footer keys: those that act on the current row.
pub fn setup_hints(card: &crate::setup::SetupCard) -> Vec<(&'static str, &'static str)> {
    card.hints()
}

/// The setup screen: the header bar, the Guardian beside the wordmark,
/// the card in the welcome block's place, and the card's four keys.
pub fn render_setup(f: &mut Frame, area: Rect, card: &crate::setup::SetupCard, v: &SetupView) {
    let p = Pal(v.color);
    let mut info = crate::pane::PaneInfo {
        model: card.model_id(),
        enforced: false,
        standalone: true,
        session: String::new(),
        color: v.color,
        mascot: v.mascot,
        animate: v.tick > 0 && !v.reduced_motion,
        shift_enter: true,
        mascot_mode: v.mode,
        version: v.version.clone(),
        connected: v.connected,
        app_installed: v.app_installed,
        app_configured: v.app_configured,
        hosted: false,
        tile: false,
        window: 0,
        brief: false,
        launcher: false,
        colors16: false,
        caps: None,
    };
    if info.model.is_empty() {
        info.model = "no model yet".to_string();
    }
    let s = PaneState::new(info);
    let r = regions_for(area, false, 1, !v.hosted);
    let t = Rect::new(
        r.transcript.x,
        r.transcript.y,
        r.transcript.width,
        r.input.bottom() - r.transcript.y,
    );
    let card_lines = setup_lines(card, t.width as usize, p);
    let room = (t.height as usize).saturating_sub(card_lines.len() + 1);
    let face = v.mascot && t.width as usize >= WELCOME_BOT_COLS && room >= MASCOT_MIN_ROWS as usize;
    // The same top as the welcome: the Guardian beside
    // the block wordmark and the byline, nothing else. The one-row header
    // only where the face does not fit.
    if r.header.height > 0 {
        // The terminal's own background: never painted.
        let bar = Style::default();
        f.render_widget(Paragraph::new("").style(bar), r.header);
        if !face {
            let inner_w = r.header.width.saturating_sub(2 * GUTTER);
            let (left, right) = header_spans(&s, inner_w as usize, p);
            let rw = width_of(&right) as u16;
            f.render_widget(
                Paragraph::new(Line::from(left)).style(bar),
                Rect::new(r.header.x + GUTTER, r.header.y, inner_w, 1),
            );
            if rw <= inner_w {
                f.render_widget(
                    Paragraph::new(Line::from(right)).style(bar),
                    Rect::new(r.header.right() - GUTTER - rw, r.header.y, rw, 1),
                );
            }
        }
    }
    let mut lines: Vec<Line<'static>> = if face {
        let text_w = (t.width as usize).saturating_sub(WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP);
        let block = block_text_rows(&s, text_w, p);
        block
            .into_iter()
            .enumerate()
            .map(|(i, (left, _))| {
                let frame = if v.reduced_motion || govrun_tui::theme::light() {
                    REST
                } else {
                    idle_face(header_face_frame(v.tick))
                };
                let mut spans = compact_welcome_face_row(i, frame, p).spans;
                spans.push(Span::raw(" ".repeat(govrun_tui::WELCOME_GAP)));
                // Hosted in the view's tile, the tile carries the brand: the
                // Guardian alone beside the card.
                if !v.hosted {
                    spans.extend(left);
                }
                Line::from(spans)
            })
            .collect()
    } else {
        Vec::new()
    };
    if !lines.is_empty() {
        lines.push(Line::raw(""));
    }
    // The model window gives up rows so the warnings and the error under it
    // stay on a short screen.
    let fitted = setup_lines_fit(
        card,
        t.width as usize,
        (t.height as usize).saturating_sub(lines.len()),
        p,
    );
    lines.extend(fitted);
    f.render_widget(Paragraph::new(lines), t);
    let hints = setup_hints(card);
    let mut v2 = Vec::new();
    for (i, (k, what)) in hints.iter().enumerate() {
        if i > 0 {
            v2.push(Span::raw(HINT_GAP));
        }
        v2.push(Span::styled(k.to_string(), p.bold(TEXT)));
        v2.push(Span::styled(format!(" {what}"), p.fg(MUTED)));
    }
    f.render_widget(Paragraph::new(Line::from(v2)), r.footer);
    match v.caps {
        Some(caps) => govrun_tui::apply_caps(f.buffer_mut(), area, caps),
        None if v.colors16 => crate::pane::to_ansi16(f.buffer_mut(), area),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observer::PaneEvent;
    use crate::pane::REACT_FLAGGED;
    use crate::pane::{PaneAction, PaneInfo};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use govrun_agent::{AskView, StatusLine, ToolCallView};
    use govrun_mascot::WardenState;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::time::{Duration, Instant};

    fn info(enforced: bool) -> PaneInfo {
        PaneInfo {
            model: "claude-sonnet-5".into(),
            enforced,
            standalone: true,
            session: "a1b2c3d4-5555-6666-7777-888899990000".into(),
            color: false,
            mascot: true,
            animate: false,
            shift_enter: true,
            mascot_mode: govrun_mascot::ColorMode::None,
            version: "0.1.0".into(),
            connected: false,
            app_installed: false,
            app_configured: true,
            hosted: false,
            tile: false,
            window: 200_000,
            brief: false,
            launcher: false,
            colors16: false,
            caps: None,
        }
    }

    fn view(id: &str, tool: &str, summary: &str) -> ToolCallView {
        ToolCallView {
            result: None,
            call_id: id.into(),
            tool: tool.into(),
            summary: summary.into(),
            bytes_returned: 0,
            subject: String::new(),
            change: None,
            image: false,
            shown: None,
        }
    }

    /// A session after one turn with a recorded and a blocked call.
    #[test]
    fn the_row_names_the_folder_and_branch_and_drops_them_in_order() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(false);
        let long = "~/SecureVector/a/very/long/folder/name/that/runs/on/govrun";
        s.place = Some((long.to_string(), Some("feat/x".to_string())));
        let at = |s: &PaneState, i: usize| -> String {
            footer_left(s, Pal(false), "", LEVELS[i])
                .iter()
                .map(|x| x.content.as_ref())
                .collect()
        };
        let full = at(&s, 1);
        assert!(full.contains("…") && full.contains(" · feat/x"), "{full}");
        assert!(full.contains("$0.") && full.contains("context"), "{full}");
        // The brand goes, then the folder shortens with the branch kept
        // and every fact, then the branch goes, then the spend, the
        // context, the mode and the model.
        let two = at(&s, 2);
        assert!(two.contains("feat/x") && two.contains("$0.") && two.contains("context"));
        assert!(two.len() < full.len(), "{two}");
        assert!(!at(&s, 3).contains("feat/x") && at(&s, 3).contains("$0."));
        assert!(!at(&s, 4).contains("$0.") && at(&s, 4).contains("context"));
        assert!(!at(&s, 5).contains("context") && at(&s, 5).contains("watch only"));
        assert!(!at(&s, 6).contains("watch only") && at(&s, 6).contains("claude-sonnet-5"));
        assert!(!at(&s, 7).contains("claude-sonnet-5"));
        let short = at(&s, 3);
        let cwd = short.split(" · ").next().unwrap().trim();
        assert!(
            cwd.ends_with("govrun") && cwd.chars().count() <= 40,
            "{short}"
        );
        assert!(at(&s, 3).len() < full.len());
        // A tile's border names the branch: the folder alone.
        s.info.tile = true;
        assert!(!at(&s, 1).contains("feat/x"));
        // Nothing known: nothing shown.
        s.place = None;
        assert!(!at(&s, 1).contains("~/"));
    }

    fn turned(enforced: bool) -> PaneState {
        let mut s = PaneState::new(info(enforced));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.begin_turn("run ls and reply in one line");
        s.apply(PaneEvent::Text("Listing the files now.".into()));
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "ls")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", "ls"),
            summary: "3 lines".into(),
            verdict: "allow".into(),
        });
        s.apply(PaneEvent::ToolStarted(view("c2", "edit", "src/x.rs")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c2", "edit", "src/x.rs"),
            summary: "blocked by policy rule 1".into(),
            verdict: "blocked".into(),
        });
        s.apply(PaneEvent::Text("Done: three files.".into()));
        s.apply(PaneEvent::Status(StatusLine {
            turn: 3,
            model: "claude-sonnet-5".into(),
            tool_calls: 2,
            input_tokens: 220,
            output_tokens: 40,
            cost_micro_usd: 120_000,
            cache_read_tokens: 780,
            cache_write_tokens: 0,
            context_tokens: 0,
            context_estimated: false,
            repaired: 0,
            from_child: false,
            decision: None,
        }));
        s.apply(PaneEvent::Context(
            "Context ▓▓▓▓▓░░░░░ 41% · 82k of 200k · compacts at 60% · last compaction never".into(),
        ));
        // The block's reaction has played out.
        s.reaction = None;
        s
    }

    /// `/prices`'s apply list keeps every choice in view: the table under
    /// it is drawn only when the rows fit too (each row says what it
    /// changes, so a small screen never applies blind).
    #[test]
    fn the_price_table_never_pushes_the_choices_out_of_view() {
        use crate::list::{ListKind, ListOverlay, ListRow};
        let rows: Vec<ListRow> = (0..6)
            .map(|i| ListRow::item(&format!("k{i}"), &format!("choice {i}"), ""))
            .collect();
        let mut l = ListOverlay::new(ListKind::PricesApply, "apply?", rows);
        l.footer = (0..12).map(|i| format!("table {i}")).collect();
        let text = |h: usize| {
            list_lines(&l, 76, h, Pal(false))
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|s| s.content.to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let small = text(18);
        assert!(
            (0..6).all(|i| small.contains(&format!("choice {i}"))),
            "{small}"
        );
        assert!(!small.contains("table 0"), "{small}");
        let tall = text(30);
        assert!(
            tall.contains("choice 5") && tall.contains("table 11"),
            "{tall}"
        );
    }

    fn draw(s: &PaneState, w: u16, h: u16) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::pane::render(f, f.area(), s)).unwrap();
        t.backend().buffer().clone()
    }

    fn rows(b: &Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    fn col_of(row: &str, needle: &str) -> usize {
        row[..row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} in {row:?}"))]
            .chars()
            .count()
    }

    /// The footer's head: the Warden's plain face (rest) and its gap.
    const FACE: &str = " o_o  ";

    /// A footer row without the face and the status line's name, gutter
    /// kept.
    /// The status line's row: the one with the call count (the hints can
    /// wrap onto their own row under it).
    fn status_row(r: &[String]) -> &String {
        r.iter()
            .rev()
            .find(|l| l.contains(" · 0 recorded") || l.contains(" · 0 checked"))
            .unwrap_or_else(|| panic!("no status row: {r:#?}"))
    }

    fn unbrand(row: &str) -> String {
        let row = match row.strip_prefix("  ").and_then(|r| r.strip_prefix(FACE)) {
            Some(rest) => format!("  {rest}"),
            None => row.to_string(),
        };
        let row = row.as_str();
        let t = row.trim_start();
        let t = t
            .strip_prefix(STATUS_BRAND)
            .or_else(|| t.strip_prefix(STATUS_BRAND_SHORT))
            .unwrap_or(t);
        format!("{}{t}", " ".repeat(row.len() - row.trim_start().len()))
    }

    /// The wordmark row's text from `◆` (beside the mascot block's face
    /// from 80x30; alone on the one-row header under it).
    fn head_of(row: &str) -> &str {
        row.find('◆').map_or(row, |i| &row[i..]).trim()
    }

    /// The last row with `needle`: the status line under the mascot block,
    /// whose session line carries the same counts.
    fn last_with<'a>(r: &'a [String], needle: &str) -> &'a String {
        r.iter()
            .rfind(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no {needle:?} in {r:#?}"))
    }

    fn row_with<'a>(r: &'a [String], needle: &str) -> (usize, &'a String) {
        r.iter()
            .enumerate()
            .find(|(_, l)| l.contains(needle))
            .unwrap_or_else(|| panic!("no {needle:?} in {r:#?}"))
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    const BOX: &str = "─│╭╮╰╯┌┐└┘";

    /// In a launcher tile the strip is on the status row alone, the wait
    /// line has the dots and the detail, and the footer's left side is the
    /// model alone; standalone keeps the brand and the mode.
    #[test]
    fn a_tile_says_the_model_and_the_mode_once_and_never_names_the_steps() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = std::time::Instant::now();
        let mut i = info(false);
        i.hosted = true;
        i.tile = true;
        let mut s = PaneState::new(i);
        s.begin_turn_at("go", t0);
        s.now_override = Some(t0 + std::time::Duration::from_secs(4));
        let r = rows(&draw(&s, 120, 30));
        let all = r.join("\n");
        assert_eq!(all.matches("perceive").count(), 0, "{all}");
        assert!(all.matches("thinking").count() <= 1, "{all}");
        assert!(all.matches("claude-sonnet-5").count() <= 2, "{all}");
        assert!(all.matches("watch only").count() <= 1, "{all}");
        // The one row under the input: face, model, mode, counts, hints.
        // The notice row under it is blank.
        let foot = &r[r.len() - 2];
        assert!(
            foot.trim_start()
                .starts_with("._.  claude-sonnet-5 · watch only · 0 recorded")
                && foot.contains("Enter send"),
            "{foot:?}"
        );
        // Nothing but the wait line sits above the input box, under the
        // mascot block the tile mirrors from 80x30.
        let top = r.iter().position(|l| l.contains('╭')).unwrap();
        assert!(
            r[MASCOT_MIN_ROWS as usize..top]
                .iter()
                .filter(|l| !l.trim().is_empty())
                .all(|l| l.contains("› go") || l.contains("thinking")),
            "{r:#?}"
        );
        // Standalone: the brand, the model and the mode.
        let full = PaneState::new(info(false));
        let mut r = rows(&draw(&full, 200, 30));
        assert_eq!(r.pop().unwrap().trim(), "", "the notice row, blank");
        let foot = r.pop().unwrap();
        assert!(
            foot.contains(STATUS_BRAND) && foot.contains("claude-sonnet-5 · watch only"),
            "{foot:?}"
        );
    }

    #[test]
    fn a_tile_drops_the_header_row_and_full_screen_keeps_it() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let header = "◆ GovRun 0.1.0";
        let full = PaneState::new(info(false));
        assert!(rows(&draw(&full, 120, 30))[0].contains(header));
        // In a launcher tile, beside the column or not: the border says it.
        for hosted in [false, true] {
            let mut i = info(false);
            i.hosted = hosted;
            i.tile = true;
            let mut s = PaneState::new(i);
            s.begin_turn("go");
            let r = rows(&draw(&s, 83, 28));
            assert!(!r.iter().any(|l| l.contains(header)), "{hosted}: {r:#?}");
        }
    }

    #[test]
    fn the_welcome_is_the_bot_four_lines_one_hint_and_the_app_note() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 30u16), (120, 29), (80, 24)] {
            let s = PaneState::new(info(false));
            let r = rows(&draw(&s, w, h));
            // No command list, no window, no brief, no app state up top.
            for gone in ["/model", "/learn", "window", "brief", "standalone", "####"] {
                assert!(!r.iter().any(|l| l.contains(gone)), "{gone}: {r:#?}");
            }
            // From 80x30 the welcome is the first frame of the mascot block:
            // the face at the gutter, beside it the wordmark
            // row, the claim, the session line and the hint; under it the
            // welcome's own rows in the text column.
            if mascot_block_shows(&s, Rect::new(0, 0, w, h)) {
                let wm = 2 + WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP;
                for i in 0..MASCOT_MIN_ROWS as usize {
                    let face = compact_welcome_face_row(i, REST, Pal(false)).to_string();
                    assert_eq!(&r[i][2..2 + face.len()], face, "{r:#?}");
                }
                assert_eq!(col_of(&r[0], "◆"), wm, "{r:#?}");
                let text: Vec<String> = r[..8]
                    .iter()
                    .map(|l| {
                        l.chars()
                            .skip(wm)
                            .collect::<String>()
                            .trim_end()
                            .to_string()
                    })
                    .collect();
                assert_eq!(text[0], "◆ GovRun 0.1.0 · harness by SecureVector");
                // Beside the face nothing else: no claim, no session line, no hint.
                assert_eq!(&text[1..4], ["", "", ""], "{w}x{h}: {r:#?}");
                assert_eq!(
                    &text[4..6],
                    ["", mode_welcome(false, false).unwrap()],
                    "{w}x{h}: {r:#?}"
                );
                assert!(
                    [
                        govrun_tui::brand::DETECTION_OFF_INSTALL.to_string(),
                        govrun_tui::brand::DETECTION_OFF_INSTALL_SHORT.to_string(),
                    ]
                    .contains(&text[6]),
                    "{w}x{h}: {r:#?}"
                );
                row_with(&r, "│ type a task ");
                continue;
            }
            // The header: product, version and the byline; nothing else.
            let head = "◆ GovRun 0.1.0 · harness by SecureVector";
            assert_eq!(r[0].trim(), head);
            assert_eq!(r[1].trim(), "", "{w}x{h}: {r:#?}");
            // The compact face fits beside the text at both standard widths.
            let with_bot = w as usize >= WELCOME_BOT_COLS + 2 * GUTTER as usize;
            if with_bot {
                for i in 0..MASCOT_MIN_ROWS as usize {
                    row_with(
                        &r,
                        compact_welcome_face_row(i, REST, Pal(false))
                            .to_string()
                            .trim(),
                    );
                }
            }
            let (ny, name) = row_with(&r, "GovRun, ");
            let wm = col_of(name, govrun_tui::PRODUCT);
            let at = if with_bot {
                2 + 13 + govrun_tui::WELCOME_GAP
            } else {
                2
            };
            assert_eq!(wm, at, "{r:#?}");
            let from = |l: &str| l.chars().skip(wm).collect::<String>();
            let text: Vec<String> = r[ny..ny + 6]
                .iter()
                .map(|l| from(l).trim_end().to_string())
                .collect();
            let title = format!("GovRun, {}", govrun_tui::HARNESS_BY);
            let claim = if w >= 100 {
                govrun_tui::WELCOME_LINE
            } else {
                govrun_tui::WELCOME_LINE_SHORT
            };
            assert_eq!(
                text,
                [
                    title.as_str(),
                    claim,
                    "",
                    "type a task and press Enter  ·  g shows every call governed",
                    mode_welcome(false, false).unwrap(),
                    text[5].as_str(),
                ],
                "{w}x{h}: {r:#?}"
            );
            // Not installed (no runtime file): the install wording, as long
            // as the width allows; never the address.
            assert!(
                [
                    govrun_tui::brand::DETECTION_OFF_INSTALL.to_string(),
                    govrun_tui::brand::DETECTION_OFF_INSTALL_SHORT.to_string(),
                ]
                .contains(&text[5]),
                "{w}x{h}: {r:#?}"
            );
            // The input's placeholder.
            row_with(&r, "│ type a task ");
        }
        // Connected: no note. The effort only when set.
        let mut i = info(false);
        i.connected = true;
        let mut s = PaneState::new(i);
        s.start_effort = "effort high".into();
        let r = rows(&draw(&s, 120, 30));
        assert!(!r.iter().any(|l| l.contains("detection off")), "{r:#?}");
        // A short screen still fits the small face; mascot=off draws none.
        let r = rows(&draw(&PaneState::new(info(false)), 80, 19));
        row_with(&r, "| o _ o |");
        let mut off = info(false);
        off.mascot = false;
        let r = rows(&draw(&PaneState::new(off), 120, 40));
        assert!(
            !r.iter().any(|l| l.contains("| o _ o |")),
            "GOVRUN_MASCOT=off"
        );
    }

    #[test]
    fn keyless_search_says_so_in_the_result_the_welcome_and_doctor() {
        let lines = |s: &PaneState, w: usize| {
            bare_welcome(s, w, 12, None, Pal(false))
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
        };
        // Keyless and no search server: its own muted row, last.
        let mut s = PaneState::new(info(false));
        s.search_keyless = true;
        let r = lines(&s, 120);
        assert!(r.iter().any(|l| l.contains(KEYLESS_WELCOME)), "{r:#?}");
        assert!(
            r.last().is_some_and(|l| l.contains("search: keyless")),
            "{r:#?}"
        );
        // Short of rows: it is the first to give way.
        let r = bare_welcome(&s, 120, 4, None, Pal(false))
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>();
        assert!(!r.iter().any(|l| l.contains("search: keyless")), "{r:#?}");
        // A key or a search MCP server: nothing said.
        s.search_keyless = false;
        assert!(!lines(&s, 120).iter().any(|l| l.contains("search:")));
        // The result and `govrun doctor` carry the same line.
        let l = govrun_core::config::KEYLESS_SEARCH_LINE;
        assert!(l.starts_with("keyless search: instant answers and Wikipedia only"));
        assert!(l.ends_with("or /mcp add a search server"));
        // A search MCP server turns the keyless note off.
        let ws = tempfile::tempdir().unwrap();
        let ext = crate::extensions::Extensions {
            hub: Some(govrun_mcp::Hub::new(
                vec![govrun_mcp::ServerEntry {
                    name: "web-search".into(),
                    def: govrun_core::ext::McpDef {
                        url: Some("https://search.example/mcp".into()),
                        ..Default::default()
                    },
                    origin: govrun_core::ext::Origin::User,
                }],
                ws.path(),
                "test",
            )),
            ..Default::default()
        };
        assert!(crate::extensions::search_server_configured(&ext));
        assert!(!crate::extensions::search_is_bare(&ext));
    }

    #[test]
    fn the_claim_line_is_long_at_120_short_at_80_and_gone_when_narrow() {
        let s = PaneState::new(info(false));
        let with_face = |w: usize| {
            let sc = welcome_bot_scale(&s, Rect::new(0, 0, w as u16, 30), w, 12);
            bare_welcome(&s, w, 12, sc, Pal(false))
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
        };
        let r = with_face(120);
        assert!(
            r.iter().any(|l| l.contains(govrun_tui::WELCOME_LINE)),
            "{r:#?}"
        );
        let r = with_face(80);
        assert!(
            !r.iter()
                .any(|l| l.contains("every decision in a local audit")),
            "{r:#?}"
        );
        assert!(
            r.iter().any(|l| l.contains(govrun_tui::WELCOME_LINE_SHORT)),
            "{r:#?}"
        );
        // Narrower than the short line: no claim, the title stays.
        let narrow = govrun_tui::WELCOME_LINE_SHORT.width() - 1;
        let r = bare_welcome(&s, narrow, 12, None, Pal(false))
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>();
        assert!(r[0].starts_with(govrun_tui::PRODUCT), "{r:#?}");
        assert!(
            !r.iter()
                .any(|l| l.contains("governed live") || l.contains("local audit")),
            "{r:#?}"
        );
        // The face on and the text too narrow for either form: no claim.
        let r = bare_welcome(&s, 70, 12, Some(govrun_mascot::Scale::Compact), Pal(false))
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>();
        assert!(r.iter().any(|l| l.contains(govrun_tui::PRODUCT)), "{r:#?}");
        assert!(
            !r.iter()
                .any(|l| l.contains("governed live") || l.contains("local audit")),
            "{r:#?}"
        );
    }

    #[test]
    fn the_setup_card_keeps_its_warnings_and_error_on_a_24_row_screen() {
        let none = |_: &str| None::<String>;
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let mut card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        card.field = crate::setup::Field::Model;
        card.warnings.push("WARNROW policy ignored".to_string());
        card.error = Some("ERRROW policy.toml does not parse".to_string());
        let v = SetupView {
            version: "0.1.0".into(),
            color: false,
            mode: govrun_mascot::ColorMode::None,
            mascot: true,
            connected: false,
            app_installed: false,
            app_configured: true,
            tick: 0,
            reduced_motion: false,
            colors16: false,
            caps: None,
            hosted: false,
        };
        // The full list, then a short one (a filter that leaves three or
        // fewer models, as a small local provider lists).
        let mut short = card.clone();
        short.typed_model = "haiku".to_string();
        assert!(short.shown_models().len() < SETUP_MODEL_ROWS);
        for card in [&card, &short] {
            for (w, h) in [(80u16, 24u16), (120, 30), (120, 40)] {
                let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
                t.draw(|f| render_setup(f, f.area(), card, &v)).unwrap();
                let r = rows(t.backend().buffer());
                assert!(r.iter().any(|l| l.contains("ERRROW")), "{w}x{h}: {r:#?}");
                assert!(r.iter().any(|l| l.contains("WARNROW")), "{w}x{h}: {r:#?}");
            }
        }
    }

    #[test]
    fn the_faceless_setup_card_has_the_one_row_header_and_no_claim() {
        let none = |_: &str| None::<String>;
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        let v = SetupView {
            version: "0.1.0".into(),
            color: false,
            mode: govrun_mascot::ColorMode::None,
            mascot: false,
            connected: false,
            app_installed: false,
            app_configured: true,
            tick: 0,
            reduced_motion: false,
            colors16: false,
            caps: None,
            hosted: false,
        };
        let last = setup_lines(&card, 120, Pal(false))
            .last()
            .map(|l| l.to_string().trim().to_string())
            .unwrap();
        assert!(!last.is_empty());
        for h in [12u16, 40] {
            let mut t = Terminal::new(TestBackend::new(120, h)).unwrap();
            t.draw(|f| render_setup(f, f.area(), &card, &v)).unwrap();
            let r = rows(t.backend().buffer());
            // Without the face: the one-row header, the card, no claim.
            assert!(r.iter().any(|l| l.contains("GovRun 0.1.0")), "{h}: {r:#?}");
            assert!(
                !r.iter().any(|l| l.contains(govrun_tui::WELCOME_LINE)),
                "{h}: {r:#?}"
            );
            // The short screen clips the model list; the tall one shows it all.
            if h == 40 {
                assert!(r.iter().any(|l| l.contains(&last)), "{h}: {r:#?}");
            }
            assert!(r.iter().any(|l| l.contains("Enter save")), "{h}: {r:#?}");
        }
    }

    #[test]
    fn with_three_rows_the_welcome_keeps_the_title_the_claim_and_the_hint() {
        let s = PaneState::new(info(false));
        let r: Vec<String> = bare_welcome(&s, 120, 3, None, Pal(false))
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert_eq!(r.len(), 3, "{r:#?}");
        assert!(r[0].starts_with(govrun_tui::PRODUCT), "{r:#?}");
        assert_eq!(r[1].trim(), govrun_tui::WELCOME_LINE, "{r:#?}");
        assert!(r[2].starts_with("type a task"), "{r:#?}");
    }

    #[test]
    fn the_mode_line_points_at_permissions_and_fits_at_80_and_120() {
        assert_eq!(mode_welcome(false, true), None);
        for (enforced, auto) in [(false, false), (true, false)] {
            let line = mode_welcome(enforced, auto).unwrap();
            assert!(line.contains("/permissions"), "{line}");
            for (w, h) in [(80u16, 24u16), (120, 30)] {
                let mut i = info(false);
                i.enforced = enforced;
                let mut s = PaneState::new(i);
                s.auto_approve = auto;
                let r = rows(&draw(&s, w, h));
                assert!(
                    r.iter().any(|l| l.trim_end().ends_with(line)),
                    "{w}x{h} {enforced} {auto}: {r:#?}"
                );
            }
        }
    }

    #[test]
    fn the_first_turn_scrolls_the_welcome_block_away() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let s = turned(false);
        let r = rows(&draw(&s, 120, 40));
        assert!(
            !r.iter().any(|l| l.contains("governance · what ran")),
            "{r:#?}"
        );
        assert!(
            !r.iter().any(|l| l.contains(govrun_tui::HARNESS_BY)),
            "{r:#?}"
        );
        let (uy, u) = row_with(&r, "› run ls and reply in one line");
        assert_eq!(col_of(u, "›"), 2);
        let (ty, tool) = row_with(&r, "● bash  ls");
        assert_eq!(col_of(tool, "●"), 4, "tool rows two in: {tool:?}");
        let (by, blocked) = row_with(&r, "✕ edit  src/x.rs");
        assert!(blocked.contains("blocked · policy"), "{blocked:?}");
        let (dy, done) = row_with(&r, "Done: three files.");
        assert_eq!(
            col_of(done, "Done"),
            4,
            "the reply in the question's text column"
        );
        assert!(
            uy < ty && ty < by && by + 1 == dy,
            "no blank row between the tool rows and the text: {r:#?}"
        );
    }

    #[test]
    fn gutters_blank_rows_and_left_edges_line_up() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = turned(true);
            s.input = "next".into();
            let b = draw(&s, w, h);
            let r = rows(&b);
            for (y, row) in r.iter().enumerate().skip(1) {
                let cells: Vec<char> = row.chars().collect();
                let edge: String = [
                    cells[0],
                    cells[1],
                    cells[w as usize - 2],
                    cells[w as usize - 1],
                ]
                .iter()
                .collect();
                assert_eq!(edge.trim(), "", "{w}x{h} row {y}: {row:?}");
            }
            // The footer's name can wrap the hints under it at 80; the
            // notice row is under the status line from 25 rows.
            let foot =
                footer_with_notice(&s, (w - 2 * GUTTER) as usize, h, Pal(false)).len() as u16;
            let area = Rect::new(0, 0, w, h);
            let block = mascot_block_shows(&s, area);
            let reg = regions_with(area, false, foot);
            let reg = if block { regions_block(area, reg) } else { reg };
            // Narrow windows wrap the facts onto a second row.
            let st = &r[h as usize - foot as usize..].join(" ");
            assert!(st.contains("2 checked · 1 blocked"), "{st:?}");
            assert_eq!(reg.status.height, 0, "no row over the input");
            assert_eq!(
                r[reg.input.y as usize - 1].trim(),
                "",
                "blank above the box"
            );
            // The input box, one blank row, the footer; a wrapped footer
            // right under the box.
            let iy = reg.input.y as usize;
            assert!(r[iy].trim_start().starts_with('╭'), "{:?}", r[iy]);
            if foot == 1 {
                assert_eq!(r[iy + 3].trim(), "");
                assert_eq!(iy + 4, h as usize - 1);
            } else {
                assert_eq!(iy + 3, h as usize - foot as usize);
            }
            // The same left edge: header text (the mascot block's face from
            // 80x30), transcript, status, box, footer.
            if block {
                let face = compact_welcome_face_row(1, REST, Pal(false)).to_string();
                assert_eq!(&r[1][2..2 + face.len()], face, "{r:#?}");
                assert_eq!(
                    col_of(&r[0], "◆"),
                    2 + WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP
                );
            } else {
                assert_eq!(col_of(&r[0], "◆"), 2);
            }
            // The footer starts with the small Warden's five cells.
            let (state, tick) = s.warden();
            let face = govrun_mascot::strip(
                state,
                govrun_tui::warden_tick(state, tick),
                govrun_mascot::ColorMode::None,
            );
            assert!(st[2..].starts_with(&face.rows[0]), "{st:?}");
            assert_eq!(col_of(&r[iy], "╭"), 2);
            assert_eq!(col_of(&r[iy + 1], "next"), 4, "text at column 5");

            let (_, u) = row_with(&r, "› run ls");
            assert_eq!(col_of(u, "›"), 2);
            // Density: the transcript's rows.
            let rows_for_text = reg.transcript.height;
            assert!(
                rows_for_text >= if w == 120 { 24 } else { 10 },
                "{w}x{h}: {rows_for_text}"
            );
            // Only the input box has a border.
            let boxed = r
                .iter()
                .filter(|l| l.chars().any(|c| BOX.contains(c)))
                .count();
            assert_eq!(boxed, 3, "{r:#?}");
        }
    }

    #[test]
    fn a_failed_audit_write_is_on_the_status_line_and_stays() {
        let live = " ._.  ";
        let mut s = turned(true);
        s.audit_missing = 2;
        assert_eq!(
            status_line_text(&s, 116),
            format!(
                "{live}2 checked · 1 blocked · audit write failed: 2 rows missing · context [#####.....] 41% of 200k · $0.12"
            )
        );
        // Narrow: the spend and the context go, the warning stays.
        assert_eq!(
            status_line_text(&s, 70),
            format!("{live}2 checked · 1 blocked · audit write failed: 2 rows missing")
        );
    }

    #[test]
    fn a_schedule_shows_on_the_status_line_only_while_one_exists() {
        govrun_tui::glyphs::force(Some(false));
        let live = " ._.  ";
        let mut s = turned(true);
        let none = status_line_text(&s, 116);
        assert!(!none.contains("⏱"), "{none}");
        s.schedule_tag = Some("⏱ #1 in 4s".into());
        assert_eq!(
            status_line_text(&s, 116),
            format!(
                "{live}2 checked · 1 blocked · ⏱ #1 in 4s · context [#####.....] 41% of 200k · $0.12"
            )
        );
        // Narrow: the spend and the context go first, the schedule stays.
        assert_eq!(
            status_line_text(&s, 50),
            format!("{live}2 checked · 1 blocked · ⏱ #1 in 4s")
        );
        // Never past the width, at any width the footer takes.
        for w in [40, 60, 80, 120] {
            for l in footer_lines(&s, w, Pal(false)) {
                let t: String = l.spans.iter().map(|x| x.content.as_ref()).collect();
                assert!(t.width() <= w, "{w}: {t}");
            }
        }
    }

    #[test]
    fn the_status_line_words_observed_and_enforced() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        // Three facts; a blocked count only when one was.
        // The face heads the row, then the facts (no live step on it).
        let live = " ._.  ";
        let s = turned(false);
        assert_eq!(
            status_line_text(&s, 116),
            format!("{live}2 recorded · 1 blocked · context [#####.....] 41% of 200k · $0.12")
        );
        let s = turned(true);
        assert_eq!(
            status_line_text(&s, 116),
            format!("{live}2 checked · 1 blocked · context [#####.....] 41% of 200k · $0.12")
        );
        // Narrow: the spend goes first, then the context; the face and the
        // counts stay.
        assert_eq!(
            status_line_text(&s, 64),
            " ._.  2 checked · 1 blocked · context 41% · $0.12"
        );
        assert_eq!(
            status_line_text(&s, 44),
            " ._.  2 checked · 1 blocked · context 41%"
        );
        assert_eq!(status_line_text(&s, 38), " ._.  2 checked · 1 blocked");
        assert_eq!(status_line_text(&s, 32), " ._.  2 checked · 1 blocked");
        // Before the first model call: no blocked count, no step.
        let fresh = PaneState::new(info(false));
        assert_eq!(
            status_line_text(&fresh, 116),
            " o_o  0 recorded · context – · $0.00"
        );
        // No turn, cache or tokens: those are in `/cost` and `/context`.
        for gone in ["turn", "cache", "tokens", "Context"] {
            assert!(!status_line_text(&s, 116).contains(gone), "{gone}");
        }
        // Hosted: the same.
        for enforced in [false, true] {
            let mut h = turned(enforced);
            h.info.hosted = true;
            assert_eq!(
                status_line_text(&h, 116),
                status_line_text(&turned(enforced), 116)
            );
        }
    }

    #[test]
    fn a_model_call_at_120x30_shows_the_wait_line_and_the_face_row() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t0 = std::time::Instant::now();
        let mut s = PaneState::new(info(false));
        s.begin_turn_at("go", t0);
        s.now_override = Some(t0 + std::time::Duration::from_secs(4));
        let r = rows(&draw(&s, 120, 30));
        // The wait line: the dots and the detail, the time at the edge.
        let (wy, wait) = row_with(&r, "●◦·  thinking");
        assert!(wait.trim_end().ends_with("4 s"), "{wait:?}");
        assert!(!wait.contains("._."), "one face per surface: {wait:?}");
        // The one row under the input: the face (held), the model, the
        // counts, the hints; no steps, no dots, nothing over the input.
        // The notice row under it is blank.
        let f = &r[r.len() - 2];
        assert!(f.contains("._.  claude-sonnet-5"), "{f:?}");
        assert!(
            f.contains("0 recorded") && f.contains("Enter send"),
            "{f:?}"
        );
        assert!(!f.contains("●") && !f.contains("thinking"), "{f:?}");
        assert!(!r.iter().any(|l| l.contains("perceive")), "{r:#?}");
        let top = r.iter().position(|l| l.contains('╭')).unwrap();
        assert!(
            r[wy + 1..top].iter().all(|l| l.trim().is_empty()),
            "only the wait line sits over the input: {r:#?}"
        );
        // The input's placeholder says how to steer.
        row_with(&r, "Enter queues the next message · Ctrl-C stops");
    }

    #[test]
    fn the_footer_has_exactly_three_hints() {
        let s = PaneState::new(info(false));
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r[38]
                .trim_end()
                .ends_with("Enter send   / commands   ? keys"),
            "{:?}",
            r[38]
        );
        assert!(
            r[38].starts_with(&format!(
                "  {FACE}claude-sonnet-5 · watch only · 0 recorded"
            )),
            "{:?}",
            r[38]
        );
        let after = unbrand(&r[38]);
        assert!(after.contains("0 recorded"), "{after:?}");
        let r = rows(&draw(&s, 80, 24));
        assert!(
            r[23]
                .trim_end()
                .ends_with("Enter send   / commands   ? keys"),
            "{r:#?}"
        );
    }

    #[test]
    fn the_model_sits_under_the_input_box_and_the_hints_wrap_at_80() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        let hints = "Enter send   / commands   ? keys";
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r[38].starts_with(&format!(
                "  {FACE}claude-sonnet-5 · watch only · 0 recorded · context – · $0.00"
            )) && r[38].ends_with(&format!("{hints}  ")),
            "{:?}",
            r[38]
        );
        // The status line right under the box at 120x40: the
        // notice row under it takes the blank row's place.
        assert!(r[37].contains('╰'), "the input box: {r:#?}");
        assert!(r[39].trim().is_empty(), "the notice row, blank");
        // 80 columns: the facts keep their row, the hints take the one under.
        let r = rows(&draw(&s, 80, 24));
        assert!(r[21].contains('╰'), "the input box: {r:#?}");
        assert!(
            r[22].starts_with(&format!(
                "  {FACE}claude-sonnet-5 · watch only · 0 recorded · context – · $0.00"
            )),
            "{r:#?}"
        );
        assert!(r[23].trim_end().ends_with(hints), "{r:#?}");
        // Narrower than the facts: they wrap onto a second row (nothing
        // dropped), the hints under them.
        let r = rows(&draw(&s, 60, 24));
        assert_eq!(
            r[21].trim_end(),
            format!("  {FACE}claude-sonnet-5 · watch only")
        );
        assert_eq!(r[22].trim_end(), "  0 recorded · context – · $0.00");
        assert!(r[23].trim_end().ends_with(hints), "{r:#?}");
        // `/model` picking another model: the loop's totals carry it.
        s.info.enforced = true;
        s.apply(PaneEvent::Totals(crate::observer::Totals {
            model: "claude-opus-5-5".into(),
            ..Default::default()
        }));
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r[38].starts_with(&format!(
                "  {FACE}claude-opus-5-5 · approvals on · 0 checked"
            )),
            "{:?}",
            r[38]
        );
        // The effort only when set, never `effort –`.
        use govrun_provider::Effort;
        for (effort, maps, want) in [
            (
                Some(Effort::Medium),
                0b1111,
                "  claude-opus-5-5 · approvals on · effort medium · 0 checked",
            ),
            (
                Some(Effort::Medium),
                0,
                "  claude-opus-5-5 · approvals on · effort n/a · 0 checked",
            ),
            (None, 0b1111, "  claude-opus-5-5 · approvals on · 0 checked"),
        ] {
            s.apply(PaneEvent::Totals(crate::observer::Totals {
                model: "claude-opus-5-5".into(),
                effort,
                effort_maps: maps,
                ..Default::default()
            }));
            let r = rows(&draw(&s, 120, 40));
            assert!(
                unbrand(status_row(&r)).starts_with(want),
                "{:?}",
                status_row(&r)
            );
            assert!(!status_row(&r).contains("effort –"), "{:?}", status_row(&r));
        }
    }

    #[test]
    fn g_opens_and_closes_the_governance_drawer() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(false);
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        assert_eq!(s.on_key(key(KeyCode::Char('g'))), PaneAction::None);
        assert!(s.drawer);
        let r = rows(&draw(&s, 120, 40));
        let (gy, g) = row_with(&r, "Governance");
        // The right third, inside the gutter.
        assert!(col_of(g, "Governance") >= 80, "{g:?}");
        for needle in [
            "2 recorded · 1 blocked · 1 waiting",
            "▾ Tool Calls (2)",
            "▸ Timeline (1 step · ",
            "▸ Context & Cost (claude-sonnet-5",
            "▸ Egress (none yet)",
            "▾ Approval Inbox (1)",
            "bash · rm -rf build",
        ] {
            let (y, _) = row_with(&r, needle);
            assert!(y > gy, "{needle}");
        }
        // Tool Calls under their header, the blocked one with its reason.
        let (ty, _) = row_with(&r, "▾ Tool Calls (2)");
        assert!(r[ty + 1].contains("● bash · ls · recorded"), "{r:#?}");
        // The row's `HH:MM` takes its columns: the reason cut.
        assert!(r[ty + 2].contains("✗ edit · src/x.rs · block"), "{r:#?}");
        // Opened, the timeline sits under TIMELINE, before CONTEXT & COST:
        // the step's calls in call order, the blocked one with its reason.
        s.toggle_sec(Sec::Timeline);
        let r = rows(&draw(&s, 120, 40));
        let (sy, step) = row_with(&r, "✓ Bash");
        assert!(step.contains("✕ Edit"), "{step:?}");
        let (cy, _) = row_with(&r, "Context & Cost");
        assert!(sy < cy);
        row_with(&r, "└ Blocked (policy rule 1)");
        s.toggle_sec(Sec::Timeline);
        // No frame (the input's is the one frame alone): the
        // card's background sets it off.
        assert!(!r[gy].contains('│'), "{:?}", r[gy]);
        let (hy, _) = row_with(&r, "g close");
        assert!(hy >= 37, "the hints are at the foot: {hy}");
        s.on_key(key(KeyCode::Char('g')));
        assert!(!s.drawer);
        assert!(
            !rows(&draw(&s, 120, 40))
                .iter()
                .any(|l| l.contains("Governance"))
        );
        // Narrow: over the transcript.
        s.on_key(key(KeyCode::Esc));
        s.input.clear();
        s.on_key(key(KeyCode::Char('g')));
        let r = rows(&draw(&s, 80, 24));
        let (_, g) = row_with(&r, "Governance");
        assert!(col_of(g, "Governance") < 10, "{g:?}");
        // Pinned: Esc acts on the input, `g` closes it.
        s.on_key(key(KeyCode::Esc));
        assert!(s.drawer);
        s.on_key(key(KeyCode::Char('g')));
        assert!(!s.drawer);
    }

    #[test]
    fn g_on_an_empty_input_closes_the_drawer_and_g_in_text_is_a_letter() {
        let mut s = PaneState::new(info(false));
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer);
        // Any key but a plain character keeps the toggle.
        s.on_key(key(KeyCode::Esc));
        // The drawer is pinned: what is typed goes to the input alone.
        s.on_key(key(KeyCode::Char('o')));
        assert!(s.drawer);
        assert_eq!(s.input, "o");
        // With text already typed, `g` is a letter.
        s.on_key(key(KeyCode::Char('g')));
        assert_eq!(s.input, "og");
        assert!(s.drawer);
        // On an empty input `g` closes it.
        s.on_key(key(KeyCode::Esc));
        assert!(s.drawer && s.input.is_empty());
        s.on_key(key(KeyCode::Char('g')));
        assert!(!s.drawer);
        s.on_key(key(KeyCode::Esc));
        // Closed, `g` in text is still a letter and opens nothing.
        s.on_key(key(KeyCode::Char('o')));
        s.on_key(key(KeyCode::Char('g')));
        assert_eq!(s.input, "og");
        assert!(!s.drawer);
        // From inside the drawer `g` closes it too.
        s.on_key(key(KeyCode::Esc));
        s.on_key(key(KeyCode::Char('g')));
        s.on_key(key(KeyCode::Tab));
        assert!(s.drawer_focus);
        s.on_key(key(KeyCode::Char('g')));
        assert!(!s.drawer && !s.drawer_focus);
    }

    #[test]
    fn typing_a_word_that_starts_with_g_on_an_empty_input_types_it_and_keeps_the_drawer_state() {
        for open in [false, true] {
            let mut s = PaneState::new(info(false));
            // Typed at 50 ms a key, inside `G_WORD`.
            let mut t = std::time::Instant::now();
            if open {
                s.open_drawer();
            }
            for c in "go on".chars() {
                t += std::time::Duration::from_millis(50);
                s.on_key_at(key(KeyCode::Char(c)), t);
            }
            assert_eq!(s.input, "go on", "open={open}");
            assert_eq!(s.drawer, open, "open={open}");
            s.input.clear();
            for c in "generate the tests".chars() {
                t += std::time::Duration::from_millis(50);
                s.on_key_at(key(KeyCode::Char(c)), t);
            }
            assert_eq!(s.input, "generate the tests", "open={open}");
            assert_eq!(s.drawer, open, "open={open}");
            // A digit, a space or punctuation after `g` types too.
            for seq in ["g2", "g ", "g."] {
                s.input.clear();
                for c in seq.chars() {
                    t += std::time::Duration::from_millis(50);
                    s.on_key_at(key(KeyCode::Char(c)), t);
                }
                assert_eq!(s.input, seq, "open={open}");
                assert_eq!(s.drawer, open, "open={open}");
            }
        }
    }

    #[test]
    fn a_character_one_second_after_g_keeps_the_drawer_open_and_types_itself() {
        let mut s = PaneState::new(info(false));
        let t0 = std::time::Instant::now();
        s.on_key_at(key(KeyCode::Char('g')), t0);
        s.on_key_at(
            key(KeyCode::Char('f')),
            t0 + std::time::Duration::from_secs(1),
        );
        assert!(s.drawer);
        assert_eq!(s.input, "f");
        // Within `G_WORD` (50 ms) the same keys are a word.
        let mut s = PaneState::new(info(false));
        s.on_key_at(key(KeyCode::Char('g')), t0);
        s.on_key_at(
            key(KeyCode::Char('o')),
            t0 + std::time::Duration::from_millis(50),
        );
        assert!(!s.drawer);
        assert_eq!(s.input, "go");
    }

    #[test]
    fn g_then_n_with_an_ask_waiting_denies_and_keeps_the_drawer_open() {
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        let t0 = std::time::Instant::now();
        s.on_key_at(key(KeyCode::Char('g')), t0);
        assert!(s.drawer);
        assert_eq!(
            s.on_key_at(
                key(KeyCode::Char('n')),
                t0 + std::time::Duration::from_millis(50)
            ),
            PaneAction::Answer {
                ask_id: "a1".into(),
                allow: false
            }
        );
        assert!(s.drawer && s.input.is_empty());
    }

    #[test]
    fn g_then_enter_toggles_the_drawer() {
        let mut s = PaneState::new(info(false));
        s.on_key(key(KeyCode::Char('g')));
        assert_eq!(s.on_key(key(KeyCode::Enter)), PaneAction::None);
        assert!(s.drawer && s.input.is_empty());
        // The seed is gone: the next letter types alone, the drawer stays.
        s.on_key(key(KeyCode::Char('o')));
        assert!(s.drawer);
        assert_eq!(s.input, "o");
        s.input.clear();
        s.on_key(key(KeyCode::Char('g')));
        s.on_key(key(KeyCode::Enter));
        assert!(!s.drawer && s.input.is_empty());
    }

    #[test]
    fn g_then_g_on_an_empty_input_toggles_twice() {
        let mut s = PaneState::new(info(false));
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer);
        s.on_key(key(KeyCode::Char('g')));
        assert!(!s.drawer && s.input.is_empty());
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer && s.input.is_empty());
    }

    #[test]
    fn the_keys_overlay_lists_the_six_keys_first() {
        let mut s = PaneState::new(info(false));
        s.on_key(key(KeyCode::Char('?')));
        assert!(s.keys_open);
        for (w, h) in [(80u16, 24u16), (120, 40)] {
            let r = rows(&draw(&s, w, h));
            let (ky, _) = row_with(&r, "Keys");
            // The six, in order, right under the title.
            for (n, (k, what)) in KEYS_FIRST.iter().enumerate() {
                let l = &r[ky + 1 + n];
                assert!(l.contains(k) && l.contains(what), "{w}x{h}: {r:#?}");
            }
            if h == 40 {
                // Then the rest, and the app's state.
                for (k, what) in KEYS.iter().skip(1) {
                    // A long text wraps: its first line carries the key.
                    let (y, l) = row_with(&r, &wrap_parts(what, KEYS_TEXT_MAX)[0]);
                    assert!(l.contains(k) && y > ky + 6, "{l:?}");
                }
                row_with(&r, STANDALONE);
            }
        }
        // In a tile `Ctrl-G agents` takes the fifth place.
        let hosted = keys_rows(true, true);
        assert_eq!(
            hosted.iter().take(6).map(|(k, _)| *k).collect::<Vec<_>>(),
            ["Enter", "Esc", "g", "/", "Ctrl-G", "Ctrl-C"]
        );
        s.on_key(key(KeyCode::Char('?')));
        assert!(!s.keys_open);
    }

    #[test]
    fn model_opens_a_picker_with_provider_window_and_price() {
        let mut s = PaneState::new(info(false));
        s.open_picker();
        let r = rows(&draw(&s, 120, 40));
        let sel = r
            .iter()
            .find(|l| l.contains("claude-sonnet-5") && l.contains("anthropic"))
            .expect("picker row");
        assert!(
            sel.contains("anthropic")
                && sel.contains("1M")
                && sel.contains("$2.00 in / $10.00 out per 1M tokens"),
            "{sel:?}"
        );
        row_with(&r, "claude-opus-5-5");
        s.on_key(key(KeyCode::Down));
        let at = s.picker.as_ref().unwrap().at;
        let id = s.picker.as_ref().unwrap().rows[at].id.clone();
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash(format!("/model {id}"))
        );
        assert!(s.picker.is_none());
    }

    #[test]
    fn a_click_expands_a_tool_row_and_the_wheel_scrolls() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(false);
        let r = rows(&draw(&s, 120, 40));
        let (y, _) = row_with(&r, "● bash  ls");
        let click = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 10,
            row: y as u16,
            modifiers: KeyModifiers::NONE,
        };
        s.on_mouse(click);
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "      3 lines");
        // A short screen: the transcript has rows to scroll.
        let _ = draw(&s, 120, 12);
        s.on_mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(s.scroll, 3);
    }

    #[test]
    fn the_setup_card_says_found_or_not_found() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let none = |_: &str| None::<String>;
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        let v = SetupView {
            version: "0.1.0".into(),
            color: false,
            mode: govrun_mascot::ColorMode::None,
            mascot: true,
            connected: false,
            app_installed: false,
            app_configured: true,
            tick: 0,
            reduced_motion: false,
            colors16: false,
            caps: None,
            hosted: false,
        };
        let draw_card = |card: &crate::setup::SetupCard, w: u16, h: u16| {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| render_setup(f, f.area(), card, &v)).unwrap();
            rows(t.backend().buffer())
        };
        let r = draw_card(&card, 120, 40);
        // Without colour the welcome's top is the one-row header (the
        // block wordmark needs colour), beside the face.
        row_with(&r, "◆ GovRun 0.1.0 · harness by SecureVector");
        row_with(
            &r,
            compact_welcome_face_row(2, REST, Pal(false))
                .to_string()
                .trim(),
        );
        // Reduced motion holds setup even with a stale animation tick.
        for tick in [71, 143] {
            let moving = SetupView { tick, ..v.clone() };
            let mut animated = Terminal::new(TestBackend::new(120, 40)).unwrap();
            animated
                .draw(|f| render_setup(f, f.area(), &card, &moving))
                .unwrap();
            assert_ne!(rows(animated.backend().buffer()), r);
            let still = SetupView {
                reduced_motion: true,
                ..moving
            };
            let mut held = Terminal::new(TestBackend::new(120, 40)).unwrap();
            held.draw(|f| render_setup(f, f.area(), &card, &still))
                .unwrap();
            assert_eq!(rows(held.backend().buffer()), r);
        }
        // The chips wrap below the label, so read the card as a whole.
        let (_, p) = row_with(&r, "provider");
        assert!(p.contains("[Anthropic]"), "{p:?}");
        let all = r.join("\n");
        assert!(
            all.contains("OpenAI-compatible") && all.contains("Ollama"),
            "{all}"
        );
        let (_, k) = row_with(&r, "ANTHROPIC_API_KEY");
        assert!(k.contains("not found"), "{k:?}");
        row_with(&r, "claude-");
        row_with(&r, "Enter save   Esc quit");
        assert!(!r.iter().any(|l| l.contains("r re-check")));
        // Hosted in the view's tile: the card and the Guardian, no header.
        let hosted = SetupView {
            version: "0.1.0".into(),
            color: false,
            mode: govrun_mascot::ColorMode::None,
            mascot: true,
            connected: false,
            app_installed: false,
            app_configured: true,
            tick: 0,
            reduced_motion: false,
            colors16: false,
            caps: None,
            hosted: true,
        };
        let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
        t.draw(|f| render_setup(f, f.area(), &card, &hosted))
            .unwrap();
        let h = rows(t.backend().buffer());
        assert!(!h.iter().any(|l| l.contains("◆ GovRun")), "{h:#?}");
        assert!(!h.iter().any(|l| l.contains(STANDALONE)), "{h:#?}");
        row_with(&h, "ANTHROPIC_API_KEY");
        row_with(&h, "Enter save   Esc quit");
        let with = |k: &str| (k == "ANTHROPIC_API_KEY").then(|| "x".to_string());
        let env = crate::setup::Env {
            var: &with,
            ollama: false,
        };
        let card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        let r = draw_card(&card, 80, 24);
        let (_, k) = row_with(&r, "ANTHROPIC_API_KEY");
        assert!(k.contains("found") && !k.contains("not found"), "{k:?}");
    }

    #[test]
    fn a_model_switch_before_the_first_turn_updates_the_window() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::Totals(crate::observer::Totals {
            model: "claude-opus-5-5".into(),
            window: 1_000_000,
            ..Default::default()
        }));
        assert_eq!(s.info.window, 1_000_000);
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "claude-opus-5-5 · watch only");
        // No reading yet: `context –`.
        let (_, st) = row_with(&r, "0 recorded · context –");
        assert!(!st.contains("0k"), "{st:?}");
        // The window in full is in `/context`'s card and `?`.
    }

    #[test]
    fn the_newline_key_follows_keyboard_enhancement() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.info.shift_enter = false;
        s.on_key(key(KeyCode::Char('?')));
        let r = rows(&draw(&s, 120, 40));
        let (_, l) = row_with(&r, "newline");
        assert!(
            l.contains("Alt-Enter") && !l.contains("Shift-Enter"),
            "{l:?}"
        );
        s.info.shift_enter = true;
        let r = rows(&draw(&s, 120, 40));
        let (_, l) = row_with(&r, "newline");
        assert!(l.contains("Shift-Enter"), "{l:?}");
        s.on_key(key(KeyCode::Esc));
        s.info.shift_enter = false;
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "│ type a task ");
        // Alt-Enter and Ctrl-J always add a line.
        s.input = "a".into();
        s.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        s.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        assert_eq!(s.input, "a\n\n");
    }

    #[test]
    fn the_drawer_never_starts_a_line_with_a_separator() {
        let mut s = turned(false);
        s.totals.model = String::new();
        s.toggle_sec(Sec::Context);
        let (lines, _) = drawer_lines(&s, 38, 40, Pal(false));
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(
            text.iter().any(|l| l.starts_with("  claude-sonnet-5 · $")),
            "{text:#?}"
        );
        assert!(
            !text.iter().any(|l| l.trim_start().starts_with('·')),
            "{text:#?}"
        );
        assert_eq!(
            wrap_parts(
                "Context ## 41% · 82k of 200k · compacts at 60% · last compaction never",
                30
            ),
            vec![
                "Context ## 41% · 82k of 200k",
                "compacts at 60%",
                "last compaction never"
            ]
        );
    }

    #[test]
    fn the_context_line_uses_the_one_token_formatter() {
        use govrun_context::{Budget, EntryKind, Heuristic, Layer, Ledger};
        // Before the first call `0 tokens of 1M`; once a turn ran, the line's own
        // estimate (`82k of 200k`), never `0k` or `1000k`.
        for (window, want) in [(1_000_000u32, "0 tokens of 1M"), (200_000, "82k of 200k")] {
            let mut ledger = Ledger::new(Budget::new(window), Heuristic);
            if window == 200_000 {
                // About 82k tokens of prompt (the heuristic's own count).
                let text = "word ".repeat(57_470);
                ledger.push(Layer::StablePrefix, EntryKind::System, text, None);
            }
            let mut s = PaneState::new(info(false));
            s.info.window = window;
            if window == 200_000 {
                s.turn = 1;
            }
            s.apply(PaneEvent::Context(ledger.context_line("never")));
            // The tokens read in the drawer (the status line keeps the
            // share).
            let t = drawer_text(&s);
            let st = t
                .iter()
                .find(|l| l.contains("Context & Cost"))
                .cloned()
                .unwrap_or_default();
            assert!(st.contains(want), "{want}: {t:#?}");
            assert!(!st.contains(" 0k") && !st.contains("1000k"), "{st:?}");
        }
    }

    #[test]
    fn the_welcome_names_the_launcher_only_when_it_is_on() {
        // Off (config off, no `GOVRUN_LAUNCHER=1`): its line is not on the
        // default screen at any size.
        for (w, h) in [(120, 40), (140, 40), (80, 24), (60, 16)] {
            let r = rows(&draw(&PaneState::new(info(false)), w, h));
            assert!(
                !r.iter().any(|l| l.contains("govrun launch")),
                "{w}x{h}: {r:#?}"
            );
        }
        // On: the welcome has no launcher line either (`?` lists it).
        let mut on = info(false);
        on.launcher = true;
        let r = rows(&draw(&PaneState::new(on), 120, 40));
        assert!(!r.iter().any(|l| l.contains("launcher · on")), "{r:#?}");
        assert!(
            !r.iter()
                .any(|l| l.contains(govrun_tui::brand::GROW_WELCOME)),
            "{r:#?}"
        );
        // Gone with the first turn, and never in the drawer.
        let mut s = turned(false);
        s.on_key(key(KeyCode::Char('g')));
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("launcher")), "{r:#?}");
    }

    #[test]
    fn plain_govrun_is_the_harness_alone_and_drops_the_launcher_hint() {
        use govrun_tui::brand::GROW_WELCOME;
        assert_eq!(GROW_WELCOME, "/launcher adds a session beside this one");
        // At every size: the harness's own screen, no launcher chrome (no
        // rail title, no tabs), and no launcher hint on the welcome.
        for (w, h) in [(160, 50), (120, 40), (80, 24)] {
            let r = rows(&draw(&PaneState::new(info(false)), w, h));
            assert!(
                !r.iter()
                    .any(|l| l.contains("Launcher") || l.contains("Agents")),
                "{w}x{h}: {r:#?}"
            );
            assert!(
                !r.iter().any(|l| l.contains(GROW_WELCOME)),
                "{w}x{h}: {r:#?}"
            );
        }
        // In a launcher tile the launcher has `n`: not said there.
        let mut tile = info(false);
        tile.tile = true;
        tile.hosted = true;
        let r = rows(&draw(&PaneState::new(tile), 120, 40));
        assert!(!r.iter().any(|l| l.contains(GROW_WELCOME)), "{r:#?}");
    }

    fn env_none() -> impl Fn(&str) -> Option<String> {
        |_: &str| None
    }

    fn open(list: crate::list::ListOverlay) -> PaneState {
        let mut s = PaneState::new(info(false));
        s.open_list(list);
        s
    }

    #[test]
    fn provider_list_renders_and_enter_opens_the_family_models() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let none = env_none();
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = open(crate::choices::provider_list(&env, None, Some("anthropic")));
            let r = rows(&draw(&s, w, h));
            row_with(&r, "pick a provider");
            let (_, a) = row_with(&r, "▸ Anthropic");
            assert!(a.contains("ANTHROPIC_API_KEY not found"), "{a:?}");
            row_with(&r, "Ollama");
            // A provider this build lacks (Google, priced only): a line,
            // the list stays.
            s.on_key(key(KeyCode::End));
            s.on_key(key(KeyCode::Enter));
            assert!(s.list.is_some());
            assert!(s.items.iter().any(|i| matches!(i, Item::Info(t)
                if t == "Google is not in this build · listed for pricing and the picker")));
            // Anthropic: the model list of that family, saving the pick.
            s.on_key(key(KeyCode::Home));
            s.on_key(key(KeyCode::Enter));
            let l = s.list.as_ref().unwrap();
            assert_eq!(l.kind, crate::list::ListKind::Model { save: true });
            let n = crate::setup::models_for(crate::setup::Provider::Anthropic).len();
            assert_eq!(l.count(), (n, n));
        }
    }

    #[test]
    fn model_list_renders_grouped_and_filtered() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = PaneState::new(info(false));
            s.key_vars = Some(
                [("ANTHROPIC_API_KEY", "k"), ("OPENAI_API_KEY", "k")]
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .into(),
            );
            s.open_model_list("");
            let r = rows(&draw(&s, w, h));
            let (sy, sel) = row_with(&r, "▸ Claude Sonnet 5");
            assert!(
                sel.contains("$2.00 in / $10.00 out per 1M tokens"),
                "{sel:?}"
            );
            if h == 40 {
                // On a short screen the selection keeps the rows above
                // it, the group header among them, out of view.
                let (ay, _) = row_with(&r, "Anthropic · this build");
                assert!(ay < sy);
            }
            // The price note, fixed at the bottom of the list.
            let (fy, _) = row_with(&r, "Prices are what the provider charges for its model");
            let (wy, _) = row_with(&r, "Wrong? /model cost update <id> <in> <out>");
            assert!(sy < fy && fy < wy, "{r:#?}");
            if h == 40 {
                row_with(&r, "OpenAI · this build");
                // Not in this build: left out of `/model`.
                assert!(!r.iter().any(|l| l.contains("not in this build")), "{r:#?}");
            }
            assert!(
                r[h as usize - 1].contains("↑/↓ ←/→ choose"),
                "{:?}",
                r[h as usize - 1]
            );
            // Typing filters; the count line says how many.
            for c in "haiku".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            let (n, all) = s.list.as_ref().unwrap().count();
            let r = rows(&draw(&s, w, h));
            row_with(&r, &format!("filter: haiku · {n} of {all}"));
            assert!(
                !r.iter()
                    .skip(1)
                    .any(|l| l.contains("claude-sonnet-5") && !l.contains("· watch only")),
                "{r:#?}"
            );
            s.on_key(key(KeyCode::Backspace));
            let r = rows(&draw(&s, w, h));
            row_with(&r, "filter: haik · ");
            // Enter on a model this build runs picks it.
            let id = s.list.as_ref().unwrap().selected().unwrap().key.clone();
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::ListPick {
                    kind: crate::list::ListKind::Model { save: false },
                    key: id
                }
            );
            assert!(s.list.is_none());
        }
    }

    #[test]
    fn a_model_without_its_key_is_marked_and_enter_still_picks_it() {
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = PaneState::new(info(false));
            s.key_vars = Some(Default::default());
            s.open_model_list("deepseek");
            let r = rows(&draw(&s, w, h));
            row_with(&r, "DeepSeek · this build · key: DEEPSEEK_API_KEY not set");
            row_with(&r, "Prices are what the provider charges");
            row_with(&r, "Wrong? /model cost update");
            let l = s.list.as_ref().unwrap();
            let row = l.rows.iter().find(|r| r.key == "deepseek-v4-pro").unwrap();
            assert!(!row.enabled, "{row:?}");
            assert!(row.note.contains("per 1M tokens"), "{row:?}");
            if w == 120 {
                row_with(&r, "key: DEEPSEEK_API_KEY not set");
            }
            // Enter still picks it: the harness saves the pick
            // and opens the "key needed" card.
            let idx = l
                .rows
                .iter()
                .position(|r| r.key == "deepseek-v4-pro")
                .unwrap();
            assert!(l.rows[idx].key_needed);
            s.list.as_mut().unwrap().at = idx;
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::ListPick {
                    kind: crate::list::ListKind::Model { save: false },
                    key: "deepseek-v4-pro".to_string()
                }
            );
            assert!(s.list.is_none());
            // With the key set, the same row is picked.
            let mut s = PaneState::new(info(false));
            s.key_vars = Some([("DEEPSEEK_API_KEY".to_string(), "k".to_string())].into());
            s.open_model_list("deepseek-v4-pro");
            let id = s.list.as_ref().unwrap().selected().unwrap().key.clone();
            assert_eq!(id, "deepseek-v4-pro");
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::ListPick {
                    kind: crate::list::ListKind::Model { save: false },
                    key: id
                }
            );
        }
    }

    /// The "key needed" card's rows as drawn, for one pick of `id`
    /// without its key, saved under `dir`.
    fn key_card_for(dir: &std::path::Path, id: &str) -> crate::keycard::KeyCard {
        let places = crate::setup::Places {
            policy: dir.join(".govrun/policy.toml"),
            user: Some(dir.join("config.toml")),
        };
        let (card, saved) = crate::keycard::for_pick(
            &places,
            &crate::setup::Choice::default(),
            id,
            &|_| None,
            crate::keycard::Shell::Posix,
        )
        .expect("the key is missing");
        saved.expect("saved");
        card
    }

    #[test]
    fn picking_a_model_without_its_key_saves_the_pick_and_opens_the_key_card() {
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let dir = tempfile::tempdir().unwrap();
            let mut s = PaneState::new(info(false));
            s.key_vars = Some(Default::default());
            s.open_model_list("deepseek-v4-pro");
            let a = s.on_key(key(KeyCode::Enter));
            let PaneAction::ListPick { key: id, .. } = a else {
                panic!("{a:?}");
            };
            // What the harness does with that pick.
            let card = key_card_for(dir.path(), &id);
            let policy = std::fs::read_to_string(dir.path().join(".govrun/policy.toml")).unwrap();
            assert!(policy.contains("model = \"deepseek-v4-pro\""), "{policy}");
            assert!(
                !std::fs::read_to_string(dir.path().join("config.toml"))
                    .unwrap_or_default()
                    .contains("key_env"),
                "no key_env written"
            );
            s.open_key_card(card);
            assert!(s.list.is_none(), "the card replaces the list");
            let r = rows(&draw(&s, w, h));
            row_with(&r, "key needed · DEEPSEEK_API_KEY");
            row_with(&r, "deepseek-v4-pro");
            row_with(&r, "▸ paste the key for this session:");
            row_with(
                &r,
                "or quit (Ctrl-D), run in the window that starts govrun:",
            );
            row_with(&r, "export DEEPSEEK_API_KEY=…");
            row_with(
                &r,
                "then start govrun again · deepseek-v4-pro stays selected",
            );
            // The footer's last row; a blank notice row may sit under it.
            let last = r.iter().rev().find(|l| !l.trim().is_empty()).unwrap();
            assert!(last.contains("Enter keep"), "{last:?}");
            // Esc: the card closes, the pick stays saved.
            assert_eq!(s.on_key(key(KeyCode::Esc)), PaneAction::None);
            assert!(s.key_card.is_none());
            assert!(matches!(s.items.last(), Some(Item::Info(t))
                if t == "deepseek-v4-pro stays selected · DEEPSEEK_API_KEY not set"));
        }
    }

    #[test]
    fn slash_model_with_a_missing_key_opens_the_same_card() {
        // `/model <id>` typed names the model exactly; the harness takes
        // it through the same pick as the list.
        assert_eq!(
            crate::slash::parse("/model deepseek-v4-pro"),
            Ok(crate::slash::Slash::Model(Some("deepseek-v4-pro".into())))
        );
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert_eq!(key_card_for(a.path(), "deepseek-v4-pro"), {
            let mut s = PaneState::new(info(false));
            s.key_vars = Some(Default::default());
            s.open_model_list("deepseek-v4-pro");
            let PaneAction::ListPick { key: id, .. } = s.on_key(key(KeyCode::Enter)) else {
                panic!("no pick");
            };
            key_card_for(b.path(), &id)
        });
        // With the key set (or a local model) there is no card.
        let places = crate::setup::Places {
            policy: a.path().join("p.toml"),
            user: None,
        };
        let set = |k: &str| (k == "DEEPSEEK_API_KEY").then(|| "k".to_string());
        assert!(
            crate::keycard::for_pick(
                &places,
                &crate::setup::Choice::default(),
                "deepseek-v4-pro",
                &set,
                crate::keycard::Shell::Posix
            )
            .is_none()
        );
        assert!(
            !a.path().join("p.toml").exists(),
            "nothing saved without a card"
        );
    }

    #[test]
    fn the_key_card_keeps_a_pasted_key_out_of_the_pane_and_the_saved_pick() {
        govrun_tui::glyphs::force(Some(false));
        let sentinel = "sk-test-SENTINEL-93";
        let dir = tempfile::tempdir().unwrap();
        let mut s = PaneState::new(info(false));
        s.open_key_card(key_card_for(dir.path(), "deepseek-v4-pro"));
        for c in sentinel.chars() {
            assert_eq!(s.on_key(key(KeyCode::Char(c))), PaneAction::None);
        }
        // Drawn masked; the input, the history and the transcript stay empty.
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("SENTINEL")), "{r:#?}");
        row_with(&r, &"•".repeat(sentinel.len()));
        assert!(s.input.is_empty());
        let a = s.on_key(key(KeyCode::Enter));
        let PaneAction::SessionKey { var, model, key: k } = &a else {
            panic!("{a:?}");
        };
        assert_eq!(
            (var.as_str(), model.as_str()),
            ("DEEPSEEK_API_KEY", "deepseek-v4-pro")
        );
        assert_eq!(k.expose(), sentinel);
        assert!(!format!("{a:?}").contains("SENTINEL"), "{a:?}");
        assert!(s.key_card.is_none() && s.input.is_empty());
        let items = format!("{:?}", s.items);
        assert!(!items.contains("SENTINEL"), "{items}");
        assert!(!items.contains("User("), "no user item: {items}");
        // Nothing under the temp home holds it (the saved pick included).
        let mut stack = vec![dir.path().to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let text = std::fs::read(&p).unwrap();
                    assert!(
                        !String::from_utf8_lossy(&text).contains(sentinel),
                        "{}",
                        p.display()
                    );
                }
            }
        }
    }

    #[test]
    fn slash_opens_the_command_list_and_enter_runs_the_command() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = PaneState::new(info(false));
            s.on_key(key(KeyCode::Char('/')));
            assert!(s.list.is_none(), "the list under the input, no overlay");
            let r = rows(&draw(&s, w, h));
            row_with(&r, "▸ /model");
            for c in "mode".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::Slash("/mode".into())
            );
            // Tab takes the command to the input for its argument.
            for c in "/comp".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            s.on_key(key(KeyCode::Tab));
            assert_eq!(s.input, "/compact ");
            let r = rows(&draw(&s, w, h));
            row_with(&r, "on|off|<N>%");
            // Nothing matching: no list, the text stays.
            s.input.clear();
            for c in "/zzqx".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            assert!(s.cmd_list().is_none() && s.input == "/zzqx");
            s.on_key(key(KeyCode::Esc));
        }
    }

    fn edited(diff: Vec<String>, note: &str, kept_note: &str) -> PaneState {
        let mut s = PaneState::new(info(false));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.begin_turn("change it");
        s.apply(PaneEvent::ToolStarted(view("c1", "edit", "edit src/a.rs")));
        s.apply(PaneEvent::ToolFinished {
            call: ToolCallView {
                result: None,
                change: Some(Box::new(govrun_tools::FileChange {
                    path: "src/a.rs".into(),
                    diff,
                    note: note.into(),
                    checkpoint: Some(1),
                    kept_note: kept_note.into(),
                    ..Default::default()
                })),
                ..view("c1", "edit", "edit src/a.rs")
            },
            summary: "edit src/a.rs (1 replacement)".into(),
            verdict: "allow".into(),
        });
        s
    }

    #[test]
    fn an_edit_row_shows_its_counts_and_the_whole_diff_when_expanded() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut diff = vec!["@@ line 3".to_string()];
        diff.extend((0..5).map(|i| format!("-old {i}")));
        diff.extend((0..5).map(|i| format!("+new {i}")));
        let mut s = edited(diff, "", "");
        let r = rows(&draw(&s, 120, 40));
        // Folded: the row carries the counts, the diff stays closed.
        let (_, l) = row_with(&r, "edit  ");
        assert!(l.contains("+5 −5"), "{l}");
        assert!(!r.iter().any(|l| l.contains("-old 0")), "{r:#?}");
        if let Some(Item::Tool(t)) = s.items.iter_mut().find(|i| matches!(i, Item::Tool(_))) {
            t.expanded = true;
        }
        s.mark_changed();
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "@@ line 3");
        row_with(&r, "-old 0");
        row_with(&r, "+new 4");
        assert!(!r.iter().any(|l| l.contains("more lines")), "{r:#?}");
    }

    #[test]
    fn binary_too_large_and_cap_rows_say_so() {
        let r = rows(&draw(&edited(vec![], "binary file changed", ""), 120, 40));
        row_with(&r, "binary file changed");
        let r = rows(&draw(
            &edited(vec![], "diff too large", "no checkpoint (cap)"),
            120,
            40,
        ));
        row_with(&r, "diff too large");
        row_with(&r, "no checkpoint (cap)");
    }

    fn files_ws() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for p in [
            "src/main.rs",
            "src/lib.rs",
            "docs/a b.md",
            ".hidden/x",
            "target/t",
        ] {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "").unwrap();
        }
        d
    }

    #[test]
    fn at_opens_the_files_filters_and_inserts_the_path() {
        let d = files_ws();
        let mut s = PaneState::new(info(false));
        s.files_root = Some(d.path().to_path_buf());
        for c in "look at ".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Char('@')));
        let l = s.list.as_ref().expect("the @ list");
        assert_eq!(l.kind, crate::list::ListKind::Mention);
        let keys: Vec<&str> = l.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["docs/", "docs/a b.md", "src/", "src/lib.rs", "src/main.rs"]
        );
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "files · type to filter");
        for c in "MAIN".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(s.input, "look at @MAIN");
        let keys: Vec<String> = s
            .list
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|r| r.key.clone())
            .collect();
        assert_eq!(keys, vec!["src/main.rs"]);
        assert_eq!(s.on_key(key(KeyCode::Tab)), PaneAction::None);
        assert!(s.list.is_none());
        assert_eq!(s.input, "look at @src/main.rs ");
        // Enter inserts too, quoted when the path has a space.
        s.on_key(key(KeyCode::Char('@')));
        for c in "a b".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.input, "look at @src/main.rs @\"docs/a b.md\" ");
    }

    #[test]
    fn typing_at_opens_the_picker_and_tab_inserts_the_path() {
        let d = files_ws();
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = PaneState::new(info(false));
            s.files_root = Some(d.path().to_path_buf());
            for c in "see ".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            s.on_key(key(KeyCode::Char('@')));
            let r = rows(&draw(&s, w, h));
            row_with(&r, "files · type to filter");
            row_with(&r, "▸ docs/");
            // The input stays in view under the small picker.
            row_with(&r, "see @");
            // Down moves, typing filters, Tab inserts a folder with its slash.
            s.on_key(key(KeyCode::Down));
            assert_eq!(
                s.list.as_ref().unwrap().selected().unwrap().key,
                "docs/a b.md"
            );
            for c in "src".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            assert_eq!(s.list.as_ref().unwrap().selected().unwrap().key, "src/");
            s.on_key(key(KeyCode::Tab));
            assert!(s.list.is_none() && s.mention.is_none());
            assert_eq!(s.input, "see @src/ ");
            s.on_key(key(KeyCode::Char('@')));
            for c in "lib".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            s.on_key(key(KeyCode::Tab));
            assert_eq!(s.input, "see @src/ @src/lib.rs ");
            // Esc closes and keeps what was typed.
            s.on_key(key(KeyCode::Char('@')));
            s.on_key(key(KeyCode::Esc));
            assert!(s.list.is_none());
        }
    }

    #[test]
    fn the_picker_shows_eight_rows_and_the_size() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..12 {
            std::fs::write(d.path().join(format!("f{i:02}.txt")), vec![b'x'; 2200]).unwrap();
        }
        let mut s = PaneState::new(info(false));
        s.files_root = Some(d.path().to_path_buf());
        s.on_key(key(KeyCode::Char('@')));
        let r = rows(&draw(&s, 120, 40));
        let shown = r.iter().filter(|l| l.contains(".txt")).count();
        assert_eq!(shown, 8, "{r:#?}");
        let (_, row) = row_with(&r, "▸ f00.txt");
        assert!(row.contains("2.1 KB"), "{row:?}");
    }

    #[test]
    fn image_files_insert_as_at_image_on_a_vision_model() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("shot one.png"), b"x").unwrap();
        std::fs::write(d.path().join("notes.txt"), b"x").unwrap();
        for vision in [true, false] {
            let m = crate::attach::ModelImages::default();
            if vision {
                m.set_for_test(true);
            }
            let mut s = PaneState::new(info(false));
            s.files_root = Some(d.path().to_path_buf());
            s.model_images = Some((m, true));
            s.on_key(key(KeyCode::Char('@')));
            for c in "shot".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            s.on_key(key(KeyCode::Enter));
            let want = if vision {
                "@image \"shot one.png\" "
            } else {
                "@\"shot one.png\" "
            };
            assert_eq!(s.input, want, "vision {vision}");
            // A text file is a plain mention either way.
            s.input.clear();
            s.on_key(key(KeyCode::Char('@')));
            for c in "notes".chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            s.on_key(key(KeyCode::Tab));
            assert_eq!(s.input, "@notes.txt ");
        }
    }

    #[test]
    fn esc_closes_the_files_and_keeps_the_text() {
        let d = files_ws();
        let mut s = PaneState::new(info(false));
        s.files_root = Some(d.path().to_path_buf());
        s.on_key(key(KeyCode::Char('@')));
        for c in "lib".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Esc));
        assert!(s.list.is_none());
        assert_eq!(s.input, "@lib");
        // `@` inside a word is a plain character.
        s.on_key(key(KeyCode::Char('@')));
        assert!(s.list.is_none());
        assert_eq!(s.input, "@lib@");
    }

    #[test]
    fn a_pem_body_shows_neither_folded_nor_expanded() {
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";
        let raw: Vec<String> = [
            "@@ line 1",
            "+-----BEGIN PRIVATE KEY-----",
            &format!("+{body}"),
            &format!("+{body}"),
            "+-----END PRIVATE KEY-----",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut s = edited(govrun_tools::redact_diff(&raw), "", "");
        for expanded in [false, true] {
            if let Some(Item::Tool(t)) = s.items.iter_mut().find(|i| matches!(i, Item::Tool(_))) {
                t.expanded = expanded;
                let copied = crate::copy::tool_text(t, expanded);
                assert!(!copied.contains(body), "{copied}");
            }
            s.mark_changed();
            let r = rows(&draw(&s, 200, 40));
            assert!(!r.iter().any(|l| l.contains(&body[..20])), "{r:#?}");
        }
    }

    #[test]
    fn the_slash_palette_still_filters_beside_the_files() {
        let d = files_ws();
        let mut s = PaneState::new(info(false));
        s.files_root = Some(d.path().to_path_buf());
        s.list = Some(crate::choices::palette(""));
        for c in "undo".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        let l = s.list.as_ref().unwrap();
        assert_eq!(l.kind, crate::list::ListKind::Palette);
        assert_eq!(l.selected().unwrap().key, "/undo");
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/undo".into())
        );
    }

    #[test]
    fn mode_resume_and_compact_lists_render_and_pick() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = open(crate::choices::mode_list(false));
            let r = rows(&draw(&s, w, h));
            let (_, o) = row_with(&r, "▸ observe");
            assert!(o.contains('●') && o.contains("record only"), "{o:?}");
            row_with(&r, "enforce  ask before risky calls");
            s.on_key(key(KeyCode::Down));
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::Slash("/mode enforce".into())
            );

            let sessions = vec![crate::session::SessionInfo {
                id: "a1b2c3d4-0000".into(),
                path: "/tmp/x.jsonl".into(),
                modified: 1_790_000_000,
                turns: 3,
                first: "fix the login bug".into(),
            }];
            let mut s = open(crate::choices::resume_list(&sessions, "other"));
            let r = rows(&draw(&s, w, h));
            let (_, row) = row_with(&r, "▸ a1b2c3d4 · ");
            assert!(
                row.contains("fix the login bug") && row.contains("3 turns"),
                "{row:?}"
            );
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::ListPick {
                    kind: crate::list::ListKind::Resume,
                    key: "a1b2c3d4-0000".into()
                }
            );

            let mut s = open(crate::choices::compact_list(60));
            let r = rows(&draw(&s, w, h));
            row_with(&r, "▸ apply now");
            row_with(&r, "dry run");
            row_with(&r, "keep <topic>");
            row_with(&r, "now 60%");
            s.on_key(key(KeyCode::End));
            s.on_key(key(KeyCode::Enter));
            let l = s.list.as_ref().expect("the percentages");
            assert_eq!(l.kind, crate::list::ListKind::CompactPct);
            assert_eq!(l.selected().unwrap().key, "60");
            s.on_key(key(KeyCode::Down));
            assert_eq!(
                s.on_key(key(KeyCode::Enter)),
                PaneAction::ListPick {
                    kind: crate::list::ListKind::CompactPct,
                    key: "70".into()
                }
            );
            let mut s = open(crate::choices::compact_list(60));
            s.on_key(key(KeyCode::Down));
            s.on_key(key(KeyCode::Down));
            s.on_key(key(KeyCode::Enter));
            assert_eq!(s.input, "/compact keep ", "Enter asks for the topic");
        }
    }

    #[test]
    fn memory_and_audit_lists_show_and_act() {
        let facts = vec![(
            "f1".to_string(),
            "convention · tests live in tests/".to_string(),
        )];
        let mut s = open(crate::choices::memory_list(&facts));
        s.on_key(key(KeyCode::Enter));
        assert!(
            s.items
                .iter()
                .any(|i| matches!(i, Item::Info(t) if t.contains("tests live in")))
        );
        // `x` arms, a second `x` forgets; any other key disarms.
        assert_eq!(s.on_key(key(KeyCode::Char('x'))), PaneAction::None);
        assert_eq!(s.hint.as_deref(), Some("x again to forget"));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.on_key(key(KeyCode::Char('x'))), PaneAction::None);
        assert_eq!(
            s.on_key(key(KeyCode::Char('x'))),
            PaneAction::ListKey {
                kind: crate::list::ListKind::Memory,
                key: "f1".into(),
                ch: 'x'
            }
        );
        // The facts arrive from off the UI thread and refresh the list.
        s.apply(PaneEvent::MemoryList(vec![]));
        assert!(s.list.is_none());
        s.apply(PaneEvent::Session("b2c3d4e5-9999".into()));
        assert_eq!(s.info.session, "b2c3d4e5-9999");
        let ev = govrun_core::Event {
            prev: None,
            id: uuid::Uuid::new_v4(),
            task_id: uuid::Uuid::new_v4(),
            at: chrono::Utc::now(),
            kind: govrun_core::EventKind::Verdict {
                tool: "bash".into(),
                verdict: govrun_core::VerdictKind::Deny,
                rule: Some("rule 1".into()),
                reason: None,
            },
        };
        let mut s = open(crate::choices::audit_list(&[ev], 20));
        let r = rows(&draw(&s, 120, 40));
        let (_, row) = row_with(&r, "verdict · bash");
        assert!(row.contains("deny"), "{row:?}");
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::ListPick {
                kind: crate::list::ListKind::Audit,
                key: "0".into()
            }
        );
    }

    #[test]
    fn an_ask_is_a_two_row_list_too() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "▸ allow");
        row_with(&r, "  deny");
        s.on_key(key(KeyCode::Down));
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "▸ deny");
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Answer {
                ask_id: "a1".into(),
                allow: false
            }
        );
        // y and n still answer.
        assert_eq!(
            s.on_key(key(KeyCode::Char('y'))),
            PaneAction::Answer {
                ask_id: "a1".into(),
                allow: true
            }
        );
    }

    #[test]
    fn the_setup_card_lists_providers_and_scrolls_its_models() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let none = env_none();
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let mut card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        let v = SetupView {
            version: "0.1.0".into(),
            color: false,
            mode: govrun_mascot::ColorMode::None,
            mascot: true,
            connected: false,
            app_installed: false,
            app_configured: true,
            tick: 0,
            reduced_motion: false,
            colors16: false,
            caps: None,
            hosted: false,
        };
        let draw_card = |card: &crate::setup::SetupCard, w: u16, h: u16| {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| render_setup(f, f.area(), card, &v)).unwrap();
            rows(t.backend().buffer())
        };
        // The model row, focused: a window of models with a count line,
        // the documented default selected.
        assert_eq!(card.model_id(), govrun_core::NATIVE_DEFAULT_MODEL);
        for (w, h) in [(120u16, 40u16), (80, 30)] {
            let r = draw_card(&card, w, h);
            row_with(&r, &format!("▸ {}", card.model_id()));
            // The header names the same model (from 100 columns).
            assert!(
                !r[0].contains(govrun_core::NATIVE_DEFAULT_MODEL),
                "{:?}",
                r[0]
            );
            let n = card.shown_models().len();
            row_with(&r, &format!("{}/{n} · type to filter", card.model + 1));
        }
        for _ in 0..3 {
            card.on_key(KeyEvent::from(KeyCode::Down), &env);
        }
        let r = draw_card(&card, 120, 40);
        row_with(&r, &format!("▸ {}", card.model_id()));
        row_with(
            &r,
            &format!("{}/{}", card.model + 1, card.shown_models().len()),
        );
        // Typing filters the window.
        for c in "haiku".chars() {
            card.on_key(KeyEvent::from(KeyCode::Char(c)), &env);
        }
        assert!(card.model_id().contains("haiku"));
        let r = draw_card(&card, 120, 40);
        row_with(&r, "filter: haiku");
        // The provider row, focused: every provider as a chip, the chosen
        // one bracketed, the cursor's note under them.
        card.on_key(KeyEvent::from(KeyCode::BackTab), &env);
        card.on_key(KeyEvent::from(KeyCode::BackTab), &env);
        assert_eq!(card.field, crate::setup::Field::Provider);
        for (w, h) in [(120u16, 40u16), (80, 30)] {
            let r = draw_card(&card, w, h);
            row_with(&r, "› provider  [Anthropic]");
            row_with(&r, "ANTHROPIC_API_KEY not found");
            row_with(&r, "OpenAI-compatible endpoint");
            row_with(&r, "DeepSeek");
            row_with(&r, "Google");
        }
        // Landing on a provider this build runs chooses it.
        card.on_key(KeyEvent::from(KeyCode::Down), &env);
        assert_eq!(card.prov_at, 1);
        assert_eq!(card.provider, crate::setup::Provider::OpenAi);
        assert_eq!(card.key_env, "OPENAI_API_KEY");
        // Enter on a provider whose key is missing goes to the key row.
        card.on_key(KeyEvent::from(KeyCode::Up), &env);
        card.on_key(KeyEvent::from(KeyCode::Enter), &env);
        assert_eq!(card.field, crate::setup::Field::Key);
    }

    #[test]
    fn chip_wrapping_does_not_depend_on_the_choice() {
        let none = env_none();
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let n = crate::choices::setup_families().len();
        for w in [70u16, 80, 120] {
            let mut counts = Vec::new();
            for pick in 0..n {
                let mut card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
                card.on_key(KeyEvent::from(KeyCode::BackTab), &env);
                card.on_key(KeyEvent::from(KeyCode::BackTab), &env);
                assert_eq!(card.field, crate::setup::Field::Provider);
                for _ in 0..pick {
                    card.on_key(KeyEvent::from(KeyCode::Right), &env);
                }
                card.prov_note.clear();
                counts.push(setup_provider_chips(&card, w as usize, Pal(false)).len());
            }
            assert!(counts.iter().all(|c| *c == counts[0]), "{w}: {counts:?}");
        }
    }

    #[test]
    fn the_provider_chips_wrap_at_120_and_page_at_60() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let none = env_none();
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let mut card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        let v = SetupView {
            version: "0.1.0".into(),
            color: false,
            mode: govrun_mascot::ColorMode::None,
            mascot: true,
            connected: false,
            app_installed: false,
            app_configured: true,
            tick: 0,
            colors16: false,
            reduced_motion: false,
            caps: None,
            hosted: false,
        };
        let draw_card = |card: &crate::setup::SetupCard, w: u16, h: u16| {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| render_setup(f, f.area(), card, &v)).unwrap();
            rows(t.backend().buffer())
        };
        let fams = crate::choices::setup_families();
        let n = fams.len();
        card.on_key(KeyEvent::from(KeyCode::BackTab), &env);
        card.on_key(KeyEvent::from(KeyCode::BackTab), &env);
        assert_eq!(card.field, crate::setup::Field::Provider);
        // 120 columns: every chip, on two or three lines under the label.
        let r = draw_card(&card, 120, 40);
        let (at, first) = row_with(&r, "› provider  [Anthropic]");
        let indent = " ".repeat(first.find('›').unwrap() + SETUP_CHIP_INDENT);
        let rest: Vec<&String> = r[at + 1..]
            .iter()
            .take_while(|l| l.starts_with(&indent) && !l.trim().is_empty())
            .filter(|l| !l.contains(" · "))
            .collect();
        assert!((1..=2).contains(&rest.len()), "{r:#?}");
        let mut shown = first.clone();
        for l in &rest {
            shown.push_str(l);
        }
        for f in &fams {
            assert!(shown.contains(f.label), "{} in {shown:?}", f.label);
        }
        assert!(rest.last().unwrap().contains("Ollama (local)"), "{rest:?}");
        row_with(&r, "ANTHROPIC_API_KEY not found · ");
        // Right walks every chip and wraps at the end, choosing as it goes.
        for i in 1..n {
            card.on_key(KeyEvent::from(KeyCode::Right), &env);
            assert_eq!(card.prov_at, i);
        }
        assert_eq!(fams[card.chosen_family().unwrap()].key, "ollama");
        card.on_key(KeyEvent::from(KeyCode::Right), &env);
        assert_eq!(card.prov_at, 0);
        assert_eq!(card.provider, crate::setup::Provider::Anthropic);
        card.on_key(KeyEvent::from(KeyCode::Left), &env);
        assert_eq!(card.prov_at, n - 1);
        // 60 columns: the cursor's chip and its place, left/right page.
        card.on_key(KeyEvent::from(KeyCode::Right), &env);
        card.on_key(KeyEvent::from(KeyCode::Right), &env);
        let r = draw_card(&card, 60, 24);
        let (_, row) = row_with(&r, "› provider  [OpenAI]");
        assert!(row.contains(&format!("‹ 2 of {n} ›")), "{row:?}");
        assert!(!r.iter().any(|l| l.contains("DeepSeek")), "{r:#?}");
        card.on_key(KeyEvent::from(KeyCode::Right), &env);
        let r = draw_card(&card, 60, 24);
        let (_, row) = row_with(&r, "› provider  ▸Google");
        assert!(row.contains(&format!("‹ 3 of {n} ›")), "{row:?}");
        row_with(&r, "GEMINI_API_KEY not found");
        // Google is not chosen: the model row keeps OpenAI's models.
        assert_eq!(card.provider, crate::setup::Provider::OpenAi);
        card.on_key(KeyEvent::from(KeyCode::Right), &env);
        let r = draw_card(&card, 60, 24);
        row_with(&r, "› provider  [DeepSeek]");
        row_with(&r, "DEEPSEEK_API_KEY not found");
        assert!(r.iter().all(|l| l.width() <= 60));
    }

    fn member(name: &str, status: govrun_team::Status) -> govrun_team::Member {
        govrun_team::Member {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            parent: Some(uuid::Uuid::new_v4()),
            depth: 1,
            task: "read the tests".into(),
            model: "claude-haiku-4-5".into(),
            mode: govrun_team::Mode::Inline,
            status,
            started: std::time::SystemTime::now(),
            finished: None,
            steps: 3,
            tokens_in: 12_000,
            tokens_out: 900,
            cost_micro_usd: 40_000,
            context_tokens: 30_000,
            context_window: 200_000,
            session_log: "/tmp/x.jsonl".into(),
            result: Some(govrun_team::Result_ {
                text: "the tests live in tests/".into(),
                summary: "the tests live in tests/".into(),
                session_log: None,
                cost_micro_usd: Some(40_000),
                handback: None,
            }),
        }
    }

    /// A pane with a team of `members` (rows that run nothing).
    fn teamed(members: Vec<govrun_team::Member>) -> PaneState {
        let mut s = PaneState::new(info(false));
        let team = govrun_team::Team::new(
            uuid::Uuid::new_v4(),
            "/tmp",
            govrun_team::TeamPolicy::default(),
        );
        for (i, mut m) in members.into_iter().enumerate() {
            m.started = std::time::UNIX_EPOCH + std::time::Duration::from_secs(i as u64);
            team.insert_row(m);
        }
        s.team = Some(crate::pane::TeamView(team));
        s
    }

    /// `main` and up to three members: a shrimp, a whale and a failed
    /// octopus.
    fn strip_team_of(n: usize) -> PaneState {
        let mut a = member("explore-1", govrun_team::Status::Running);
        a.context_tokens = 4_000;
        let mut b = member("review-1", govrun_team::Status::Done);
        b.context_tokens = 160_000;
        let mut c = member("test-1", govrun_team::Status::Failed);
        c.context_tokens = 110_000;
        let mut s = teamed([a, b, c].into_iter().take(n).collect());
        s.input_tokens = 41_200;
        s.output_tokens = 3_100;
        s.totals.cost_micro_usd = 120_000;
        s.ctx = Some((90_000, false));
        s
    }

    fn strip_team() -> PaneState {
        strip_team_of(3)
    }

    /// The row under the input box's bottom border.
    fn under_input(r: &[String]) -> (usize, String) {
        let y = r
            .iter()
            .rposition(|l| l.trim_start().starts_with('╰'))
            .unwrap();
        (y + 1, r[y + 1].clone())
    }

    #[test]
    fn the_orchestrator_leads_the_strip() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let s = strip_team();
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let r = rows(&draw(&s, w, h));
            let (_, row) = under_input(&r);
            let row = row.trim_end();
            let main = col_of(row, "main");
            for name in ["explore-1", "review-1", "test-1"] {
                assert!(col_of(row, &name[..4]) > main, "{w}: {row}");
            }
            // main is the session's own agent: the status line's face.
            assert_eq!(
                &row[..row.find(" main").unwrap()].trim(),
                &"agents   o_o",
                "{row}"
            );
        }
        // Each child is a Guardian in its state: running thinks, done
        // rests, failed is blocked. Four agents at 120: the cost gives
        // way; at 80 the tokens too.
        assert_eq!(
            under_input(&rows(&draw(&s, 120, 40))).1.trim_end(),
            "  agents   o_o main 41.2k↓ 3.1k↑   ._. explore-1 12.0k↓ 900↑   \
             o_o review-1 12.0k↓ 900↑   x_x test-1 12.0k↓ 900↑"
        );
        assert_eq!(
            under_input(&rows(&draw(&s, 80, 24))).1.trim_end(),
            "  agents   o_o main   ._. explore-1   o_o review-1   x_x test-1"
        );
        // Three agents at 120: with room, the starred cost.
        let three = strip_team_of(2);
        assert_eq!(
            under_input(&rows(&draw(&three, 120, 40))).1.trim_end(),
            "  agents   o_o main 41.2k↓ 3.1k↑ $0.12*   ._. explore-1 12.0k↓ 900↑ $0.04*   \
             o_o review-1 12.0k↓ 900↑ $0.04*"
        );
        assert_eq!(
            under_input(&rows(&draw(&three, 80, 24))).1.trim_end(),
            "  agents   o_o main   ._. explore-1   o_o review-1"
        );
    }

    #[test]
    fn the_strip_renders_at_120x40_and_80x24() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        // A unit-rendered golden: the bottom rows of each size.
        let s = strip_team();
        let tail = |w: u16, h: u16, n: usize| -> Vec<String> {
            let r = rows(&draw(&s, w, h));
            r[r.len() - n..]
                .iter()
                .map(|l| l.trim_end().to_string())
                .collect()
        };
        let rule = |w: usize| format!("  ╭{}╮", "─".repeat(w - 6));
        let bottom = |w: usize| format!("  ╰{}╯", "─".repeat(w - 6));
        let strip = |w: u16| {
            if w >= 120 {
                "  agents   o_o main 41.2k↓ 3.1k↑   ._. explore-1 12.0k↓ 900↑   \
                 o_o review-1 12.0k↓ 900↑   x_x test-1 12.0k↓ 900↑"
            } else {
                "  agents   o_o main   ._. explore-1   o_o review-1   x_x test-1"
            }
        };
        // Under the strip: the one-row footer and the blank notice row
        // at 120; at 80 the status facts wrap onto a second row, the hints a third, and no
        // notice row is drawn while none shows. The spend is the session
        // total, the members' included.
        for (w, h, under) in [
            (
                120u16,
                40u16,
                &[
                    "   o_o  claude-sonnet-5 · watch only · 0 recorded · context [#####.....] 45% of 200k · $0.24",
                    "",
                    "                                                                                      Enter send   / commands   ? keys",
                ][..],
            ),
            (
                80,
                24,
                &[
                    "   o_o  GovRun harness · claude-sonnet-5 · watch only",
                    "  0 recorded · context [#####.....] 45% of 200k · $0.24",
                    "                                              Enter send   / commands   ? keys",
                ][..],
            ),
        ] {
            let t = tail(w, h, 4 + under.len());
            assert_eq!(t[0], rule(w as usize), "{t:#?}");
            assert!(t[1].starts_with("  │ type a task"), "{t:#?}");
            assert_eq!(t[2], bottom(w as usize), "{t:#?}");
            assert_eq!(t[3], strip(w), "{t:#?}");
            assert_eq!(&t[4..], under, "{t:#?}");
            assert!(
                t.iter()
                    .all(|l| unicode_width::UnicodeWidthStr::width(l.as_str()) <= w as usize)
            );
        }
    }

    #[test]
    fn agents_list_renders_members_and_x_twice_arms_stop() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let members = vec![
                member("explore-1", govrun_team::Status::Done),
                member("review-1", govrun_team::Status::Running),
            ];
            let mut s = open(crate::choices::agents_list(&members));
            let r = rows(&draw(&s, w, h));
            let (_, a) = row_with(&r, "▸ ● explore-1 · done · claude-haiku-4-5");
            assert!(a.contains("$0.04") && a.contains("from "), "{a:?}");
            row_with(&r, "review-1 · running");
            assert!(
                r[h as usize - 1].contains("x stop"),
                "{:?}",
                r[h as usize - 1]
            );
            s.on_key(key(KeyCode::Char('x')));
            assert_eq!(s.hint.as_deref(), Some("x again to stop"));
        }
    }

    #[test]
    fn context_card_renders_in_the_drawer() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let mut s = PaneState::new(info(false));
            s.drawer_detail = Some((
                "Context".into(),
                vec![
                    "select 4 · write 1 · compress 6 · isolate 1 · ≈ 61k saved".into(),
                    "turn 3 · compress · folded turns 1–2 · ≈ 12k saved".into(),
                ],
            ));
            s.drawer = true;
            let r = rows(&draw(&s, w, h));
            let (cy, _) = row_with(&r, "Context");
            let (sy, _) = row_with(&r, "select 4 · write 1");
            assert!(cy < sy);
            row_with(&r, "turn 3 · compress");
        }
    }

    #[test]
    fn the_help_card_follows_the_transcript_width_beside_the_drawer() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(false);
        s.apply(PaneEvent::HelpScreen(false));
        // The drawer opens after the card was asked for.
        s.drawer = true;
        let (w, h) = (120u16, 60u16);
        let b = draw(&s, w, h);
        let r = rows(&b);
        let area = Rect::new(0, 0, w, h);
        let foot = footer_lines(&s, (w - 2 * GUTTER) as usize, Pal(false)).len() as u16;
        let reg = beside_drawer(area, regions_with(area, false, foot), true);
        let d = drawer_rect(area, &reg);
        let tw = reg.transcript.width as usize;
        let left: Vec<String> = r
            .iter()
            .map(|row| row.chars().take(d.x as usize).collect())
            .collect();
        let card = crate::help_screen::first_screen(tw.saturating_sub(2), false);
        assert!(!card.is_empty());
        for row in &card {
            // Indented two, no row is wider than the narrowed transcript.
            assert!(row.width() + 2 <= tw, "{row:?} wider than {tw}");
            let t = row.trim();
            if !t.is_empty() {
                assert!(left.iter().any(|l| l.contains(t)), "{t:?} whole: {r:#?}");
            }
        }
        // The card laid out once at the full width would have run under it.
        assert!(
            crate::help_screen::first_screen(usize::from(w) - 6, false)
                .iter()
                .any(|row| row.width() + 2 > tw)
        );
    }

    #[test]
    fn a_model_error_note_keeps_aws_reason_beside_the_drawer() {
        govrun_tui::glyphs::force(Some(false));
        // What the Bedrock access-denied error says, through the
        // note the turn loop builds from it.
        let err = "bad request: AWS denied access to model `us.anthropic.claude-haiku-5-5-v1:0` in us-east-1: anthropic.claude-haiku-5-5 is not available for this account, contact AWS Sales · enable access to this model in the Bedrock console (Model access) in us-east-1, or check that your IAM identity may call bedrock:InvokeModelWithResponseStream";
        let note = format!(
            "model call failed: {}",
            govrun_agent::turn::model_error_note(err)
        );
        let mut s = turned(false);
        s.transcript_rows = false;
        s.apply(PaneEvent::Note(govrun_agent::NoteKind::Error, note));
        // Laid out once at the full width, then the drawer opens.
        let _ = draw(&s, 120, 30);
        s.drawer = true;
        let (w, h) = (120u16, 30u16);
        let r = rows(&draw(&s, w, h));
        let area = Rect::new(0, 0, w, h);
        let foot = footer_lines(&s, (w - 2 * GUTTER) as usize, Pal(false)).len() as u16;
        let reg = beside_drawer(area, regions_with(area, false, foot), true);
        let d = drawer_rect(area, &reg);
        let left: String = r
            .iter()
            .map(|row| row.chars().take(d.x as usize).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ");
        let left = left.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(left.contains("not available for this account"), "{left}");
        assert!(left.contains("enable"), "{left}");
    }

    #[test]
    fn the_side_drawer_narrows_the_transcript_so_no_line_runs_under_it() {
        let words: Vec<String> = (0..90).map(|k| format!("w{k:02}")).collect();
        let text = words.join(" ");
        // 120 columns: the drawer sits beside; every word stays whole left
        // of it and no transcript cell lies inside it.
        let mut s = turned(false);
        s.apply(PaneEvent::Text(format!("{text}\n")));
        s.drawer = true;
        let (w, h) = (120u16, 40u16);
        let b = draw(&s, w, h);
        let r = rows(&b);
        let area = Rect::new(0, 0, w, h);
        let foot = footer_lines(&s, (w - 2 * GUTTER) as usize, Pal(false)).len() as u16;
        let reg = beside_drawer(area, regions_with(area, false, foot), true);
        let d = drawer_rect(area, &reg);
        assert_eq!(
            reg.transcript.right() + GUTTER,
            d.x,
            "one gutter before the drawer"
        );
        let left: Vec<String> = r
            .iter()
            .map(|row| row.chars().take(d.x as usize).collect())
            .collect();
        for wd in &words {
            assert!(
                left.iter().any(|l| l.contains(wd.as_str())),
                "{wd} whole: {r:#?}"
            );
        }
        for y in d.y..d.bottom() {
            let inside: String = (d.x..d.right()).map(|x| b[(x, y)].symbol()).collect();
            assert!(
                !inside.contains("w0") && !inside.contains("w5"),
                "{inside:?}"
            );
        }
        // The line wraps at the narrower width.
        let longest = left
            .iter()
            .filter(|l| l.contains("w0") || l.contains("w4"))
            .map(|l| l.trim_end().chars().count())
            .max()
            .unwrap();
        assert!(longest <= reg.transcript.right() as usize, "{longest}");
        assert!(longest > (reg.transcript.right() - 8) as usize, "{longest}");
        // 90 columns: the drawer covers the transcript whole, as before.
        let narrow = Rect::new(0, 0, 90, 30);
        let base = regions_with(narrow, false, foot);
        let same = beside_drawer(narrow, base, true);
        assert_eq!(same.transcript, base.transcript);
        assert_eq!(drawer_rect(narrow, &same).width, base.transcript.width);
        // Closed, nothing changes at any width.
        let wide = regions_with(area, false, foot);
        assert_eq!(beside_drawer(area, wide, false).transcript, wide.transcript);
    }
    #[test]
    fn precedent_notes_learn_and_plans_lists_open_and_act() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let rows_p = vec![crate::pane::PrecedentRow {
            task: "fix the login bug".into(),
            date: "2026-09-20".into(),
            outcome: "completed".into(),
            tokens: 38_000,
            outline: vec!["src/auth.rs · fn login".into()],
            blocked: vec!["bash rm -rf target".into()],
        }];
        let mut s = PaneState::new(info(false));
        s.precedent = rows_p.clone();
        s.open_list(crate::choices::precedent_list(&rows_p));
        let r = rows(&draw(&s, 120, 40));
        let (_, row) = row_with(&r, "▸ fix the login bug");
        assert!(row.contains("2026-09-20 · completed · 38k"), "{row:?}");
        s.on_key(key(KeyCode::Enter));
        assert!(s.drawer && s.list.is_none());
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "Precedent fix the login bug");
        row_with(&r, "src/auth.rs · fn login");
        row_with(&r, "bash rm -rf target");

        let notes = vec![("plan".to_string(), "step 1 · step 2".to_string())];
        let mut s = open(crate::choices::notes_list(&notes));
        let r = rows(&draw(&s, 80, 24));
        row_with(&r, "▸ plan");
        s.on_key(key(KeyCode::Enter));
        assert!(
            s.items
                .iter()
                .any(|i| matches!(i, Item::Info(t) if t == "step 1 · step 2"))
        );

        let learn = vec![
            crate::pane::LearnRow {
                number: 1,
                kind: "tools".into(),
                text: "stop re-reading lib.rs".into(),
                saving_tokens: 9_000,
            },
            crate::pane::LearnRow {
                number: 2,
                kind: "bash".into(),
                text: "run the narrow test".into(),
                saving_tokens: 3_000,
            },
        ];
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::LearnList(learn));
        let r = rows(&draw(&s, 120, 40));
        let (_, row) = row_with(&r, "▸ tools · stop re-reading lib.rs");
        assert!(row.contains("≈ 9k saved"), "{row:?}");
        assert_eq!(
            s.on_key(key(KeyCode::Char('a'))),
            PaneAction::None,
            "nothing selected"
        );
        s.on_key(key(KeyCode::Enter));
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Enter));
        assert_eq!(
            s.on_key(key(KeyCode::Char('a'))),
            PaneAction::Slash("/learn apply 1,2".into())
        );

        let mut s = open(crate::choices::plans_list(&["review".to_string()]));
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.input, "/run review ");
    }

    #[test]
    fn the_compaction_card_shows_kept_folded_and_the_receipt() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::CompactCard(vec![
            "compaction · 84k → 31k tokens of 200k".into(),
            "keeps · the brief · the last 2 turns".into(),
            "fold turns 1–6 into the summary · ≈ 40k".into(),
            "applied · 84k → 31k".into(),
        ]));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "auto · context: compacted · 84k → 31k · 6 stubs".into(),
        ));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let r = rows(&draw(&s, w, h));
            row_with(&r, "┌ compaction · 84k → 31k");
            row_with(&r, "│ keeps · the brief");
            row_with(&r, "│ applied · 84k → 31k");
            row_with(&r, "┌ auto · context: compacted");
        }
    }

    #[test]
    fn sixteen_colours_and_no_colour_render_as_asked() {
        let mut i = info(false);
        i.color = true;
        i.mascot_mode = govrun_mascot::ColorMode::TrueColor;
        i.colors16 = true;
        let b = draw(&PaneState::new(i.clone()), 120, 40);
        for c in b.content() {
            for col in [c.fg, c.bg] {
                assert!(
                    !matches!(col, Color::Rgb(..)) && !matches!(col, Color::Indexed(n) if n > 15),
                    "{col:?}"
                );
            }
        }
        assert!(
            b.content()
                .iter()
                .any(|c| matches!(c.fg, Color::Indexed(7 | 15))),
            "the near-white accent as white"
        );
        // No colour (NO_COLOR): nothing painted, the bot in shaded glyphs.
        let mut mono = info(false);
        mono.color = false;
        let b = draw(&PaneState::new(mono), 120, 40);
        assert!(
            b.content()
                .iter()
                .all(|c| c.fg == Color::Reset && c.bg == Color::Reset)
        );
        let r = rows(&b);
        row_with(
            &r,
            compact_welcome_face_row(2, REST, Pal(false))
                .to_string()
                .trim(),
        );
    }

    fn drawer_text(s: &PaneState) -> Vec<String> {
        drawer_lines(s, 60, 40, Pal(false))
            .0
            .iter()
            .map(|l| {
                unstamp(
                    &l.spans
                        .iter()
                        .map(|x| x.content.as_ref())
                        .collect::<String>(),
                )
            })
            .collect()
    }

    /// `row` without a trailing `  HH:MM` stamp and the spaces
    /// before it: the rows' words, as the older tests read them.
    fn unstamp(row: &str) -> String {
        let t = row.trim_end();
        let b = t.as_bytes();
        let n = b.len();
        let stamp = n >= 7
            && b[n - 3] == b':'
            && [n - 5, n - 4, n - 2, n - 1]
                .iter()
                .all(|&i| b[i].is_ascii_digit())
            && b[n - 7..n - 5] == *b"  ";
        if stamp {
            t[..n - 5].trim_end().to_string()
        } else {
            t.to_string()
        }
    }

    /// One turn with one allowed call, enforced.
    fn quiet_turn() -> PaneState {
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("list the files");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "ls src")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", "ls src"),
            summary: "3 lines".into(),
            verdict: "allow".into(),
        });
        s.apply(PaneEvent::Status(StatusLine {
            turn: 1,
            model: "claude-sonnet-5".into(),
            cost_micro_usd: 10_000,
            ..StatusLine::default()
        }));
        s.apply(PaneEvent::Context(
            "Context ▓░░░░░░░░░ 1% · 1k of 1M · compacts at 60% · last compaction never · 0 spilled"
                .into(),
        ));
        s
    }

    #[test]
    fn the_egress_section_lists_destinations_live_and_says_what_it_cannot_see() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let dest = |host: &str, named| PaneEvent::Egress {
            host: host.into(),
            port: 443,
            named,
        };
        // No destination yet, no shell command: no limit line.
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("hi");
        s.toggle_sec(Sec::Egress);
        let t = drawer_text(&s);
        assert!(t.contains(&"▾ Egress (none yet)".to_string()), "{t:#?}");
        assert!(!t.join(" ").contains("not seen"), "{t:#?}");
        // A shell command ran: what it reaches by itself is not seen.
        let mut s = quiet_turn();
        s.toggle_sec(Sec::Egress);
        s.apply(dest("example.com", true));
        s.apply(dest("docs.rs", false));
        s.apply(dest("example.com", true));
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l == "▾ Egress (2 hosts)")
            .unwrap_or_else(|| panic!("{t:#?}"));
        // Newest first, a repeat counted, a named one marked.
        assert_eq!(t[at + 1], "  example.com:443 · named · 2 calls");
        assert_eq!(t[at + 2], "  docs.rs:443");
        let rest = t[at + 3..].join(" ");
        assert!(
            rest.contains("lists hosts a call names; not what a shell command")
                && rest.contains("a shell command"),
            "{t:#?}"
        );
        assert!(!rest.contains("MCP server"), "{t:#?}");
        // Capped, the rest counted.
        for i in 0..10 {
            s.apply(dest(&format!("h{i}.test"), true));
        }
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l == "▾ Egress (12 hosts)")
            .unwrap_or_else(|| panic!("{t:#?}"));
        assert_eq!(t[at + 1], "  h9.test:443 · named");
        assert!(
            t.contains(&format!("  +{} more", 12 - EGRESS_ROWS)),
            "{t:#?}"
        );
        // A new session starts with none.
        s.clear_session(&crate::observer::Cleared {
            old_task: uuid::Uuid::new_v4(),
            old_session: "s1".into(),
            new_task: uuid::Uuid::new_v4(),
            session: "s2".into(),
            receipt_error: None,
        });
        let t = drawer_text(&s);
        assert!(t.iter().any(|l| l.ends_with("Egress (none yet)")), "{t:#?}");
    }

    #[test]
    fn local_destinations_are_listed_and_counted_apart() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_turn();
        s.toggle_sec(Sec::Egress);
        // A browser driven at a local page: the call that names it.
        let nav = |s: &mut PaneState, id: &str, url: &str| {
            let mut v = view(
                id,
                "mcp__playwright__browser_navigate",
                "playwright.browser_navigate",
            );
            v.subject = url.into();
            s.apply(PaneEvent::ToolStarted(v.clone()));
            s.apply(PaneEvent::ToolFinished {
                call: v,
                summary: "ok".into(),
                verdict: "allow".into(),
            });
        };
        for i in 0..12 {
            nav(&mut s, &format!("n{i}"), "http://127.0.0.1:8766/");
        }
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l == "▾ Egress (1 local)")
            .unwrap_or_else(|| panic!("{t:#?}"));
        assert_eq!(t[at + 1], "  127.0.0.1:8766 · local · 12 calls");
        // A remote host the audit recorded, and localhost and ::1 named.
        s.apply(PaneEvent::Egress {
            host: "example.com".into(),
            port: 443,
            named: true,
        });
        nav(&mut s, "l1", "http://localhost:3000/board");
        nav(&mut s, "l2", "http://[::1]:9000/");
        // A remote URL is the audit's to record, never the pane's guess.
        nav(&mut s, "r1", "https://docs.rs/");
        let t = drawer_text(&s);
        assert!(
            t.iter().any(|l| l == "▾ Egress (1 host · 3 local)"),
            "{t:#?}"
        );
        assert!(t.iter().any(|l| l == "  localhost:3000 · local"), "{t:#?}");
        assert!(t.iter().any(|l| l == "  [::1]:9000 · local"), "{t:#?}");
        assert!(!t.iter().any(|l| l.contains("docs.rs")), "{t:#?}");
        // A loopback row the audit sent reads local too.
        let mut s = quiet_turn();
        s.toggle_sec(Sec::Egress);
        s.apply(PaneEvent::Egress {
            host: "127.0.0.1".into(),
            port: 8080,
            named: false,
        });
        let t = drawer_text(&s);
        assert!(t.iter().any(|l| l == "▾ Egress (1 local)"), "{t:#?}");
        assert!(t.iter().any(|l| l == "  127.0.0.1:8080 · local"), "{t:#?}");
        // A blocked call reached nothing.
        let mut s = quiet_turn();
        s.toggle_sec(Sec::Egress);
        let mut v = view("b1", "mcp__playwright__browser_navigate", "x");
        v.subject = "http://127.0.0.1:8766/".into();
        s.apply(PaneEvent::ToolStarted(v.clone()));
        s.apply(PaneEvent::ToolFinished {
            call: v,
            summary: "blocked by policy rule 1".into(),
            verdict: "blocked".into(),
        });
        let t = drawer_text(&s);
        assert!(t.iter().any(|l| l == "▾ Egress (none yet)"), "{t:#?}");
    }

    #[test]
    fn the_drawer_opens_tool_calls_only_and_headers_carry_the_facts() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let s = quiet_turn();
        let t = drawer_text(&s);
        assert_eq!(t[1], "1 checked · 0 blocked · 0 waiting", "{t:#?}");
        assert_eq!(t[2], "");
        assert_eq!(t[3], "▾ Tool Calls (1)");
        assert_eq!(t[4], "  ● bash · ls src · allowed");
        assert!(t[5].starts_with("▸ Timeline (1 step · "), "{t:#?}");
        assert_eq!(
            t[6],
            "▸ Context & Cost (claude-sonnet-5 · $0.01 · 1k of 1M)"
        );
        assert_eq!(t[7], "▸ Egress (none yet)");
        assert_eq!(t[8], "▸ Approval Inbox (0)");
        assert_eq!(t.len(), 9, "{t:#?}");
        // Observed, the first word is `recorded`; notes only when kept.
        let mut o = quiet_turn();
        o.info.enforced = false;
        o.totals.notes = vec![("plan".into(), "x".into())];
        let t = drawer_text(&o);
        assert_eq!(t[1], "1 recorded · 0 waiting · notes kept 1");
    }

    #[test]
    fn a_blocked_call_opens_tool_calls_again_and_an_ask_opens_the_inbox() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_turn();
        s.toggle_sec(Sec::Tools);
        assert!(drawer_text(&s).contains(&"▸ Tool Calls (1)".to_string()));
        s.apply(PaneEvent::ToolStarted(view("c2", "bash", "rm -rf build")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c2", "bash", "rm -rf build"),
            summary: "blocked by policy rule 3: destructive delete".into(),
            verdict: "blocked".into(),
        });
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l == "▾ Tool Calls (2)")
            .expect("open");
        assert_eq!(t[at + 2], "  ✗ bash · rm -rf build · blocked · rule 3");
        assert!(t.contains(&"▸ Approval Inbox (0)".to_string()), "{t:#?}");
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "git push".into(),
            reason: None,
            decision: None,
        }));
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l == "▾ Approval Inbox (1)")
            .expect("forced open");
        assert_eq!(t[at + 1], "  bash · git push");
        assert!(t[1].ends_with("1 waiting"), "{t:#?}");
        // Nothing else opened itself.
        assert!(t.iter().any(|l| l.starts_with("▸ Timeline")));
    }

    #[test]
    fn the_inbox_redacts_secrets_and_replaces_bidi_overrides() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let key_id = "AKIAFAKEFAKEFAKEFAKE";
        let mut s = quiet_turn();
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: format!("aws s3 ls --key {key_id} \u{202e}txt.exe"),
            reason: Some(format!("rule 2: uses {key_id} \u{202e}here")),
            decision: None,
        }));
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l == "▾ Approval Inbox (1)")
            .expect("forced open");
        let row = &t[at + 1];
        assert!(row.contains("[redacted:aws]"), "{row}");
        assert!(!row.contains(key_id), "{row}");
        assert!(t.iter().all(|l| !l.contains('\u{202e}')), "{t:#?}");
        assert!(t.iter().all(|l| !l.contains(key_id)), "{t:#?}");
    }

    #[test]
    fn enter_toggles_a_header_and_the_open_set_survives_a_new_turn() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_turn();
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer);
        // Open, the cursor already stands on TOOL CALLS.
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Tools)));
        s.on_key(key(KeyCode::Tab));
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Enter));
        assert!(s.sec_open(Sec::Timeline));
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "▾ Timeline (1 step");
        row_with(&r, "↑/↓ move   Enter open   Tab back   g close");
        // Space closes TOOL CALLS.
        s.on_key(key(KeyCode::Up));
        s.on_key(key(KeyCode::Char(' ')));
        assert!(s.drawer && !s.sec_open(Sec::Tools));
        let _ = draw(&s, 120, 40);
        s.on_key(key(KeyCode::Esc));
        assert!(s.drawer && !s.drawer_focus);
        s.begin_turn("again");
        assert!(s.drawer);
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "▾ Timeline (1 step");
        row_with(&r, "▸ Tool Calls (1)");
        // A click on a header toggles it too.
        let (y, l) = row_with(&r, "▸ Egress");
        let x = col_of(l, "▸ Egress") as u16;
        s.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: x + 2,
            row: y as u16,
            modifiers: KeyModifiers::NONE,
        });
        assert!(s.sec_open(Sec::Egress));
        let r = rows(&draw(&s, 120, 40));
        let (ey, _) = row_with(&r, "▾ Egress (none yet)");
        // A shell command ran: what it reaches by itself is not listed.
        assert!(r[ey + 1].contains("lists hosts a call names"), "{r:#?}");
    }

    #[test]
    fn the_drawer_has_no_legend_took_line_or_context_bar() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_turn();
        s.toggle_sec(Sec::Timeline);
        s.toggle_sec(Sec::Context);
        let t = drawer_text(&s);
        let all = t.join("\n");
        for gone in ["Took", "■ model", "Context #", "#####"] {
            assert!(!all.contains(gone), "{gone}: {all}");
        }
        // The glyph path draws no legend (its cells differ by shape); the
        // colour path's legend is the timeline's own test.
        let (_, head) = row_with(&t, "▾ Timeline (");
        assert!(head.contains("1 step · ") && head.contains(" s"), "{head}");
        let (cy, _) = row_with(&t, "▾ Context & Cost");
        assert_eq!(t[cy + 1], "  claude-sonnet-5 · $0.01 · turn 1 · cache -");
        // Under the total, muted: what the figure is.
        assert_eq!(t[cy + 2], "  estimate · vendor bill may differ slightly");
        assert_eq!(t[cy + 3], "  /cost explains");
        // The context bar in place of `1k of 1M · compacts at
        // 60%`, the share of the picked model's window.
        assert_eq!(t[cy + 4], "  context [#.........] 1% of 1M");
        assert_eq!(t[cy + 5], "  last compaction never · 0 spilled");
    }

    #[test]
    fn the_empty_drawer_is_listening_with_five_closed_headers() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let s = PaneState::new(info(false));
        let t = drawer_text(&s);
        assert_eq!(t[1], "listening");
        let heads: Vec<&String> = t.iter().filter(|l| l.starts_with('▸')).collect();
        assert_eq!(heads.len(), 5, "{t:#?}");
        assert!(!t.iter().any(|l| l.starts_with('▾')), "{t:#?}");
        assert_eq!(t.len(), 3 + 5, "{t:#?}");
        // With a team, AGENTS sits after TIMELINE, closed.
        let mut s = PaneState::new(info(false));
        s.team = Some(crate::pane::TeamView(govrun_team::Team::new(
            uuid::Uuid::new_v4(),
            "/tmp",
            govrun_team::TeamPolicy::default(),
        )));
        let t = drawer_text(&s);
        assert_eq!(t[4], "▸ Timeline (no turns yet)");
        assert!(!t.iter().any(|l| l.contains("Agents")), "{t:#?}");
        s.plan_line = Some("plan · 1 step · done".into());
        assert_eq!(drawer_text(&s)[5], "▸ Subagents (0 running)");
    }

    #[test]
    fn hosted_the_drawer_names_subagents_and_hides_them_while_there_are_none() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let team = || {
            Some(crate::pane::TeamView(govrun_team::Team::new(
                uuid::Uuid::new_v4(),
                "/tmp",
                govrun_team::TeamPolicy::default(),
            )))
        };
        let mut i = info(false);
        i.hosted = true;
        let mut s = PaneState::new(i);
        s.team = team();
        // No sub-agent yet: no section, so nothing contradicts the view's
        // header (`1 agent running`).
        let t = drawer_text(&s);
        assert!(!t.iter().any(|l| l.contains("Agents")), "{t:#?}");
        assert!(!s.gov_sections().contains(&Sec::Agents));
        // Once one runs (a plan run here), titled SUBAGENTS.
        s.plan_line = Some("plan · 1 step · done".into());
        let t = drawer_text(&s);
        assert_eq!(t[5], "▸ Subagents (0 running)", "{t:#?}");
        assert!(!t.iter().any(|l| l.contains("▸ Agents")), "{t:#?}");
        // Plain: the same, hidden while there are none.
        let mut s = PaneState::new(info(false));
        s.team = team();
        assert!(!drawer_text(&s).iter().any(|l| l.contains("Agents")));
        s.plan_line = Some("plan · 1 step · done".into());
        assert_eq!(drawer_text(&s)[5], "▸ Subagents (0 running)");
    }

    #[test]
    fn many_tool_calls_fold_their_oldest_into_one_line() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("read it all");
        for i in 0..50 {
            let id = format!("c{i}");
            let what = format!("f{i}.rs");
            s.apply(PaneEvent::ToolStarted(view(&id, "read", &what)));
            s.apply(PaneEvent::ToolFinished {
                call: view(&id, "read", &what),
                summary: "ok".into(),
                verdict: "allow".into(),
            });
        }
        let (lines, _) = drawer_lines(&s, 60, 20, Pal(false));
        assert!(lines.len() <= 20, "{}", lines.len());
        let t: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        let (y, more) = row_with(&t, "… ");
        assert!(more.ends_with(" earlier"), "{more}");
        assert!(t[y + 1].contains("read ·"));
        assert!(t.iter().any(|l| l.contains("f49.rs")), "newest last");
    }

    fn line_text(l: &Line) -> String {
        l.spans.iter().map(|x| x.content.as_ref()).collect()
    }

    #[test]
    fn effort_list_has_five_rows_the_current_marked_and_an_unmapped_level_muted() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use govrun_provider::Effort;
        let mut s = PaneState::new(info(false));
        // claude-sonnet-5 maps every level; pretend it cannot map `max`.
        s.totals.effort_maps = 0b0111;
        s.set_effort(Some(Effort::High));
        s.open_effort_list();
        let l = s.list.as_ref().expect("the /effort list");
        assert_eq!(l.kind, crate::list::ListKind::Effort);
        let labels: Vec<&str> = l.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            ["default (provider's own)", "low", "medium", "high", "max"]
        );
        let marked: Vec<&str> = l
            .rows
            .iter()
            .filter(|r| r.marked)
            .map(|r| r.key.as_str())
            .collect();
        assert_eq!(marked, ["high"]);
        let r = rows(&draw(&s, 120, 40));
        let (_, h) = row_with(&r, "▸ high");
        assert!(h.contains('●'), "{h:?}");
        let (_, m) = row_with(&r, "max");
        assert!(m.contains("· n/a"), "{m:?}");
        // Muted in colour: the unmapped row draws in the muted colour, a
        // mapped one does not.
        let lines = list_lines(l, 80, 20, Pal(true));
        let style_of = |needle: &str| {
            lines
                .iter()
                .find(|x| line_text(x).trim_start().starts_with(needle))
                .map(|x| x.style.fg)
                .unwrap_or_else(|| panic!("no {needle}"))
        };
        assert_eq!(style_of("max"), Some(MUTED));
        assert_ne!(style_of("low"), Some(MUTED));
        // The unmapped row is still reached and picked.
        s.on_key(key(KeyCode::Down));
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/effort max".into())
        );
        assert!(
            footer_model(&s).contains("effort n/a"),
            "{}",
            footer_model(&s)
        );
    }

    #[test]
    fn picking_an_effort_changes_the_footer_word_on_the_next_draw_and_off_restores_the_dash() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r[38].starts_with(&format!(
                "  {FACE}claude-sonnet-5 · watch only · 0 recorded"
            )),
            "{:?}",
            r[38]
        );
        s.open_effort_list();
        // default is marked; two down is `medium`.
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Down));
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/effort medium".into())
        );
        assert!(s.list.is_none());
        let r = rows(&draw(&s, 120, 40));
        assert!(
            unbrand(status_row(&r))
                .starts_with("  claude-sonnet-5 · watch only · effort medium · 0 recorded"),
            "{:?}",
            status_row(&r)
        );
        // The list now marks medium; `default` sets it back.
        s.open_effort_list();
        let l = s.list.as_ref().unwrap();
        assert_eq!(l.selected().unwrap().key, "medium");
        s.set_effort(None);
        let r = rows(&draw(&s, 120, 40));
        assert!(
            unbrand(status_row(&r)).starts_with("  claude-sonnet-5 · watch only · 0 recorded")
                && !status_row(&r).contains("effort"),
            "{:?}",
            status_row(&r)
        );
    }

    #[test]
    fn the_footer_says_effort_na_when_the_model_cannot_map_the_level() {
        // The loop's totals after `/model` to a model with no effort map:
        // the level is kept, the word is `n/a`.
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::Totals(crate::observer::Totals {
            model: "gemini-3.8-flash".into(),
            effort: Some(govrun_provider::Effort::High),
            effort_maps: 0,
            ..Default::default()
        }));
        let r = rows(&draw(&s, 120, 40));
        assert!(
            unbrand(status_row(&r))
                .starts_with("  gemini-3.8-flash · watch only · effort n/a · 0 recorded"),
            "{:?}",
            status_row(&r)
        );
        // The pane's own guess agrees before the loop answers.
        s.set_effort(Some(govrun_provider::Effort::Low));
        assert!(footer_model(&s).contains("effort n/a"));
    }

    #[test]
    fn notes_x_twice_clears_the_selected_note_after_the_notes_change() {
        let note = |k: &str| (k.to_string(), format!("text {k}"));
        let mut s = PaneState::new(info(false));
        s.totals.notes = vec![note("a"), note("b"), note("c"), note("d"), note("")];
        s.open_list(crate::choices::notes_list(&s.totals.notes));
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Char('x')));
        assert_eq!(
            s.on_key(key(KeyCode::Char('x'))),
            PaneAction::ListKey {
                kind: crate::list::ListKind::Notes,
                key: "b".into(),
                ch: 'x'
            }
        );
        // The loop's totals drop `b` while the list stays open.
        s.apply(PaneEvent::Totals(crate::observer::Totals {
            notes: vec![note("a"), note("c"), note("d"), note("")],
            ..Default::default()
        }));
        let l = s.list.as_ref().expect("still open");
        assert_eq!(l.selected().unwrap().label, "c");
        s.on_key(key(KeyCode::Char('x')));
        assert_eq!(
            s.on_key(key(KeyCode::Char('x'))),
            PaneAction::ListKey {
                kind: crate::list::ListKind::Notes,
                key: "c".into(),
                ch: 'x'
            },
            "exactly the selected note, never the one now at its old index"
        );
        // An unkeyed note has no key to clear by.
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.list.as_ref().unwrap().selected().unwrap().label, "note 5");
        s.on_key(key(KeyCode::Char('x')));
        assert_eq!(s.on_key(key(KeyCode::Char('x'))), PaneAction::None);
    }

    #[test]
    fn the_drawer_cursor_stays_in_view_and_survives_the_team_going_away() {
        use crate::pane::{Sec, Stop};
        let mut s = PaneState::new(info(false));
        s.team = Some(crate::pane::TeamView(govrun_team::Team::new(
            uuid::Uuid::new_v4(),
            "/tmp",
            govrun_team::TeamPolicy::default(),
        )));
        // A plan run: SUBAGENTS shows (hidden while there are none).
        s.plan_line = Some("plan · 1 step · done".into());
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer);
        s.on_key(key(KeyCode::Tab));
        // A short screen: the drawer shows only some of its headers.
        let visible = |s: &PaneState| {
            let h = s.hits.borrow();
            h.drawer_rows.contains(&s.gov_at)
        };
        draw(&s, 100, 18);
        assert!(
            s.hits.borrow().drawer_max > 0,
            "the drawer scrolls at this size"
        );
        for _ in 0..s.gov_stops().len() {
            s.on_key(key(KeyCode::Down));
            draw(&s, 100, 20);
            assert!(visible(&s), "{:?} off screen", s.gov_at);
        }
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Inbox)));
        for _ in 0..s.gov_stops().len() {
            s.on_key(key(KeyCode::Up));
            draw(&s, 100, 20);
            assert!(visible(&s), "{:?} off screen", s.gov_at);
        }
        s.on_key(key(KeyCode::End));
        draw(&s, 100, 20);
        assert!(visible(&s));
        // On AGENTS when the team goes: Down lands on the next section,
        // Up from there goes back to TIMELINE.
        s.on_key(key(KeyCode::Home));
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Agents)));
        s.team = None;
        draw(&s, 100, 20);
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Context)));
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Timeline)));
        s.gov_at = Some(Stop::Header(Sec::Agents));
        s.on_key(key(KeyCode::Up));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Timeline)));
    }

    /// A fake AWS key id and a right-to-left override, for the overlay tests.
    const FAKE_KEY: &str = "AKIAFAKEFAKEFAKEFAKE";

    /// The rows an overlay draws when opened in the pane.
    fn overlay_rows(l: crate::list::ListOverlay) -> Vec<String> {
        let mut s = PaneState::new(info(false));
        s.open_list(l);
        rows(&draw(&s, 140, 40))
    }

    /// The overlay drew the redaction marker and neither the key nor the
    /// override anywhere.
    fn assert_redacted(r: &[String]) {
        row_with(r, "[redacted:aws]");
        assert!(r.iter().all(|l| !l.contains(FAKE_KEY)), "{r:#?}");
        assert!(r.iter().all(|l| !l.contains('\u{202e}')), "{r:#?}");
    }

    #[test]
    fn the_memory_overlay_redacts_secrets_and_replaces_bidi_overrides() {
        let facts = vec![(
            "f1".to_string(),
            format!("deploys with {FAKE_KEY} \u{202e}gpj.exe"),
        )];
        let l = crate::choices::memory_list(&facts);
        assert!(
            l.rows[0].label.contains("[redacted:aws]"),
            "{:?}",
            l.rows[0]
        );
        assert_redacted(&overlay_rows(l));
    }

    #[test]
    fn the_notes_overlay_redacts_secrets_and_replaces_bidi_overrides() {
        let notes = vec![
            (
                format!("k\u{202e}ey {FAKE_KEY}"),
                format!("token {FAKE_KEY} \u{202e}here"),
            ),
            (String::new(), format!("unkeyed {FAKE_KEY} \u{202e}x")),
        ];
        let l = crate::choices::notes_list(&notes);
        for r in &l.rows {
            assert!(r.label.contains("[redacted:aws]") || r.label.starts_with("note "));
            assert!(r.note.contains("[redacted:aws]"), "{r:?}");
            assert!(!format!("{}{}", r.label, r.note).contains('\u{202e}'));
        }
        assert_redacted(&overlay_rows(l));
    }

    #[test]
    fn the_precedent_overlay_redacts_secrets_and_replaces_bidi_overrides() {
        let p = crate::pane::PrecedentRow {
            task: format!("rotate {FAKE_KEY} \u{202e}now"),
            date: "2026-09-01".into(),
            outcome: format!("done \u{202e}{FAKE_KEY}"),
            tokens: 12_000,
            outline: Vec::new(),
            blocked: Vec::new(),
        };
        let l = crate::choices::precedent_list(&[p]);
        assert!(
            l.rows[0].label.contains("[redacted:aws]"),
            "{:?}",
            l.rows[0]
        );
        assert!(l.rows[0].note.contains("[redacted:aws]"), "{:?}", l.rows[0]);
        assert_redacted(&overlay_rows(l));
    }

    #[test]
    fn the_agents_overlay_redacts_secrets_and_replaces_bidi_overrides() {
        let mut m = member("explore-1", govrun_team::Status::Done);
        m.name = format!("ex\u{202e}plore {FAKE_KEY}");
        m.model = format!("model-{FAKE_KEY}");
        let l = crate::choices::agents_list(&[m]);
        assert!(
            l.rows[0].label.contains("[redacted:aws]"),
            "{:?}",
            l.rows[0]
        );
        assert_redacted(&overlay_rows(l));
    }

    #[test]
    fn the_resume_overlay_redacts_secrets_and_replaces_bidi_overrides() {
        let s = crate::session::SessionInfo {
            id: "a1b2c3d4-5555-6666-7777-888899990000".into(),
            path: "/tmp/s.jsonl".into(),
            modified: 1_780_000_000,
            turns: 2,
            first: format!("use {FAKE_KEY} \u{202e}fdp.exe"),
        };
        let l = crate::choices::resume_list(&[s], "");
        assert!(
            l.rows[0].label.contains("[redacted:aws]"),
            "{:?}",
            l.rows[0]
        );
        assert_redacted(&overlay_rows(l));
    }

    #[test]
    fn the_run_overlay_drops_plan_names_outside_the_safe_set() {
        let names = vec![
            "review".to_string(),
            "ship-v1.2_x".to_string(),
            "evil\u{202e}lmot".to_string(),
            "has space".to_string(),
            "esc\u{1b}[2J".to_string(),
        ];
        let l = crate::choices::plans_list(&names);
        let keys: Vec<&str> = l.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["review", "ship-v1.2_x"]);
        let r = overlay_rows(l);
        assert!(
            r.iter()
                .all(|l| !l.contains('\u{202e}') && !l.contains("evil"))
        );
    }

    #[test]
    fn plan_names_skip_a_file_named_with_a_bidi_character() {
        let d = tempfile::tempdir().unwrap();
        let plans = d.path().join(".govrun").join("plans");
        std::fs::create_dir_all(&plans).unwrap();
        std::fs::write(plans.join("review.toml"), "").unwrap();
        std::fs::write(plans.join("evil\u{202e}lmot.toml"), "").unwrap();
        assert_eq!(crate::plan_names(d.path()), ["review"]);
    }

    #[test]
    fn the_compaction_card_redacts_secrets_and_replaces_bidi_overrides() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::CompactCard(vec![
            format!("compaction · \u{202e}{FAKE_KEY}"),
            format!("keeps · the brief · {FAKE_KEY}"),
            format!("fold turns 1–6 \u{202e}into {FAKE_KEY} · ≈ 40k"),
            "applied · 84k → 31k".into(),
        ]));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            format!("auto · context: compacted · {FAKE_KEY} \u{202e}x"),
        ));
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "┌ compaction · \u{fffd}[redacted:aws]");
        row_with(&r, "│ keeps · the brief · [redacted:aws]");
        row_with(&r, "┌ auto · context: compacted · [redacted:aws]");
        assert_redacted(&r);
    }

    #[test]
    fn team_event_lines_redact_secrets_and_replace_bidi_overrides() {
        let t = team_event_line(&govrun_team::TeamEventKind::Lease {
            path: format!("keys/{FAKE_KEY}\u{202e}.txt"),
            by: "explore-1".into(),
        });
        assert!(t.contains("[redacted:aws]"), "{t}");
        assert!(!t.contains(FAKE_KEY) && !t.contains('\u{202e}'), "{t}");
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    /// A standalone state with a long folder, a branch, a context reading
    /// and a spend.
    fn long_place_state() -> PaneState {
        let mut s = turned(false);
        s.place = Some((
            "~/SecureVector/a/very/long/folder/name/that/runs/on/and/on/govrun".to_string(),
            Some("feat/x".to_string()),
        ));
        s
    }

    fn footer_at(s: &PaneState, cols: usize) -> Vec<String> {
        footer_lines(s, cols - 2 * GUTTER as usize, Pal(false))
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn standalone_120_columns_keeps_the_facts_and_moves_the_hints_to_a_second_row() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let f = footer_at(&long_place_state(), 120);
        assert_eq!(f.len(), 2, "{f:#?}");
        // The facts wrap onto a second row instead of the folder or the
        // branch going: row one the place and the model, row two the facts
        // with the hints beside them.
        for want in ["feat/x", "claude-sonnet-5", "watch only"] {
            assert!(f[0].contains(want), "{want}: {f:#?}");
        }
        for want in [
            "recorded",
            "context [#",
            "of 200k",
            "$0.",
            "Enter send",
            "? keys",
        ] {
            assert!(f[1].contains(want), "{want}: {f:#?}");
        }
        assert!(!f[0].contains("Enter send"), "{f:#?}");
        eprintln!("FOOTER120 row1: {:?}\nFOOTER120 row2: {:?}", f[0], f[1]);
    }

    #[test]
    fn standalone_200_columns_is_one_row_with_everything() {
        let f = footer_at(&long_place_state(), 200);
        assert_eq!(f.len(), 1, "{f:#?}");
        for want in [
            "feat/x",
            "watch only",
            "recorded",
            "context",
            "$0.",
            "Enter send",
        ] {
            assert!(f[0].contains(want), "{want}: {f:#?}");
        }
        // The folder up to CWD_MAX, not the short form.
        let cwd_len = f[0].split(" · ").next().unwrap().trim().chars().count();
        assert!(cwd_len > crate::place::CWD_SHORT, "{f:#?}");
    }

    #[test]
    fn standalone_70_columns_shortens_the_folder_and_drops_facts_in_order() {
        let s = long_place_state();
        let f = footer_at(&s, 70);
        let row = &f[0];
        let cwd = row.split(" · ").next().unwrap().trim();
        assert!(cwd.chars().count() <= 40 + 6, "{f:#?}");
        // Spend before context before mode before model.
        if !row.contains("context") {
            assert!(!row.contains("$0."), "{f:#?}");
        }
        if !row.contains("watch only") {
            assert!(!row.contains("context") && !row.contains("$0."), "{f:#?}");
        }
        if !row.contains("claude-sonnet-5") {
            assert!(!row.contains("watch only"), "{f:#?}");
        }
        // Narrower still, the order holds at every width.
        for cols in 30..=120 {
            let r = footer_at(&s, cols).remove(0);
            if !r.contains("context") {
                assert!(!r.contains("$0."), "{cols}: {r}");
            }
            if !r.contains("watch only") {
                assert!(!r.contains("context"), "{cols}: {r}");
            }
        }
    }

    #[test]
    fn a_tile_at_110_columns_keeps_one_row_and_never_shows_the_branch() {
        let mut s = long_place_state();
        s.info.hosted = true;
        s.info.tile = true;
        let f = footer_at(&s, 110);
        assert_eq!(f.len(), 1, "{f:#?}");
        assert!(!f[0].contains("feat/x"), "{f:#?}");
        assert!(
            f[0].contains("claude-sonnet-5") && f[0].contains("recorded"),
            "{f:#?}"
        );
    }

    #[test]
    fn a_narrow_standalone_footer_wraps_the_facts_instead_of_dropping_them() {
        govrun_tui::glyphs::force(Some(false));
        for w in [48usize, 36] {
            let mut s = PaneState::new(info(false));
            s.place = Some((
                "~/SecureVector/a/very/long/folder/name/that/runs/on/govrun".to_string(),
                Some("feat/x".to_string()),
            ));
            assert!(!s.info.hosted);
            let (f, facts) = footer_lines_split(&s, w, Pal(false));
            let t: Vec<String> = f
                .iter()
                .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
                .collect();
            assert_eq!(facts, 2, "{w}: {t:#?}");
            let all = t.join("\n");
            assert!(all.contains('$') && all.contains("context"), "{w}: {t:#?}");
            assert!(all.contains("recorded"), "{w}: {t:#?}");
            for row in &t {
                assert!(row.width() <= w, "{w}: {row:?}");
            }
        }
    }

    #[test]
    fn wrapped_facts_keep_the_notice_under_the_last_fact_row() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = long_place_state();
        s.notice("queue: empty · /queue <task> adds one");
        let (plain, facts) = footer_lines_split(&s, 48, Pal(false));
        assert_eq!(facts, 2);
        let v = footer_with_notice(&s, 48, 24, Pal(false));
        assert_eq!(v.len(), plain.len() + 1);
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|x| x.content.as_ref())
                .collect::<String>()
        };
        assert!(text(&v[1]).contains("recorded"), "{:?}", text(&v[1]));
        assert!(text(&v[2]).contains("queue: empty"), "{:?}", text(&v[2]));
        assert!(text(&v[3]).contains("Enter"), "{:?}", text(&v[3]));
        // A short screen keeps today's dropping ladder (no extra row).
        let short = footer_with_notice(&s, 48, 12, Pal(false));
        assert_eq!(short.len(), 3, "{short:#?}");
    }

    #[test]
    fn a_tile_footer_still_stays_one_row() {
        let mut s = long_place_state();
        s.info.hosted = true;
        s.info.tile = true;
        for w in [110usize, 80, 60] {
            let (f, facts) = footer_lines_split(&s, w, Pal(false));
            assert_eq!((f.len(), facts), (1, 1), "{w}");
        }
    }

    fn footer_text(s: &PaneState) -> String {
        footer_spans(s, Pal(false))
            .iter()
            .map(|x| x.content.to_string())
            .collect()
    }

    #[test]
    fn spend_reads_the_same_on_the_status_line_drawer_tile_and_exit_line() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_turn();
        s.totals.cost_micro_usd = 1_160;
        s.status.cost_micro_usd = 0;
        assert_eq!(govrun_core::money::usd_text(1_160), "$0.0012");
        let st = status_line_text(&s, 116);
        assert!(st.ends_with("· $0.0012"), "{st}");
        let t = drawer_text(&s);
        assert!(
            t.iter()
                .any(|l| l.starts_with("▸ Context & Cost") && l.contains("$0.0012")),
            "{t:#?}"
        );
        assert!(
            crate::pane::status_text(&s).starts_with("spend $0.0012 · "),
            "{}",
            crate::pane::status_text(&s)
        );
        let exit = crate::exit_line(&s, "repo", "a1b2c3d4-5555", crate::Finish::Completed);
        assert!(exit.ends_with(" · $0.0012"), "{exit}");
        // Ctrl-C twice: the session word is `stopped by you`, the name
        // said as `--plain` and the view say it.
        let exit = crate::exit_line(&s, "repo", "a1b2c3d4-5555", crate::Finish::Interrupted);
        assert_eq!(
            exit,
            "agent repo (a1b2c3d4) · stopped by you · 1 checked · 0 blocked · $0.0012"
        );
        // A call without a usage report: the zero is unknown, and says so.
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Hint,
            govrun_agent::turn::NO_USAGE_NOTE.into(),
        ));
        let exit = crate::exit_line(&s, "repo", "a1b2c3d4-5555", crate::Finish::Completed);
        assert!(exit.ends_with(" · $0.0012 · cost unknown"), "{exit}");
        // `/clear` empties the transcript but the session still had a call
        // without usage: the exit line keeps saying so.
        s.clear_session(&crate::observer::Cleared {
            old_task: uuid::Uuid::nil(),
            old_session: s.info.session.clone(),
            new_task: uuid::Uuid::nil(),
            session: s.info.session.clone(),
            receipt_error: None,
        });
        let exit = crate::exit_line(&s, "repo", "a1b2c3d4-5555", crate::Finish::Completed);
        assert!(exit.ends_with(" · cost unknown"), "{exit}");
        // One turn is one turn.
        assert_eq!(crate::pane::plural(1u32, "turn", "turns"), "1 turn");
        assert_eq!(crate::pane::plural(2u32, "turn", "turns"), "2 turns");
    }

    #[test]
    fn counts_read_by_mode_on_the_status_line_drawer_tile_and_exit_line() {
        for enforced in [false, true] {
            let mut s = quiet_turn();
            s.info.enforced = enforced;
            let want = if enforced {
                "1 checked · 0 blocked"
            } else {
                "1 recorded"
            };
            // The status line names a blocked count only when one was.
            let st = status_facts_text(&s, 116);
            let head = if enforced { "1 checked" } else { "1 recorded" };
            assert!(st.starts_with(&format!("{head} · context")), "{st}");
            let t = drawer_text(&s);
            assert_eq!(t[1], format!("{want} · 0 waiting"), "{t:#?}");
            let tile = crate::pane::status_text(&s);
            assert!(tile.contains(&format!(" · {want} · memory")), "{tile}");
            let exit = crate::exit_line(&s, "repo", "a1b2c3d4-5555", crate::Finish::Completed);
            assert!(
                exit.starts_with(&format!("agent repo (a1b2c3d4) · completed · {want} · $")),
                "{exit}"
            );
            // Never the other mode's word.
            let other = if enforced { "recorded" } else { "checked" };
            for l in [&st, &t[1], &tile, &exit] {
                assert!(!l.contains(other), "{l}");
            }
        }
    }

    #[test]
    fn an_interrupted_turn_counts_shows_the_command_and_says_stopped_by_you_once() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.begin_turn("list the files");
        s.apply(PaneEvent::Text("Listing".into()));
        // The running turn's number is in `/cost`, not the status line.
        assert_eq!(s.turn, 1);
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", r#"{"command":"ls"}"#),
            summary: "not run: the turn stopped (interrupted)".into(),
            verdict: "not run".into(),
        });
        // The loop's line and an older wording: one `turn stopped by you`.
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Error,
            "interrupted".into(),
        ));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Error,
            "turn stopped: interrupted".into(),
        ));
        s.apply(PaneEvent::TurnDone {
            stop: "interrupted".into(),
            totals: crate::observer::Totals {
                turns: 1,
                ..crate::observer::Totals::default()
            },
        });
        let r = rows(&draw(&s, 120, 40));
        let (_, l) = row_with(&r, "◌ bash  ls");
        assert!(l.contains("not run"), "{l}");
        assert!(!r.iter().any(|l| l.contains("{\"")), "{r:#?}");
        let lines = r
            .iter()
            .filter(|l| l.contains("turn stopped by you"))
            .count();
        assert_eq!(lines, 1, "{r:#?}");
        assert!(
            !r.iter()
                .any(|l| l.contains("interrupted") && !l.contains("not run")),
            "{r:#?}"
        );
        assert!(!r.iter().any(|l| l.contains("turn stopped:")), "{r:#?}");
        // The agent's own wording reads the same, still once.
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Error,
            "turn stopped by you".into(),
        ));
        let r = rows(&draw(&s, 120, 40));
        assert_eq!(
            r.iter()
                .filter(|l| l.contains("turn stopped by you"))
                .count(),
            1,
            "{r:#?}"
        );
        // An input cut short still gives its command, never JSON.
        let cut = crate::pane::ToolRow {
            call_id: "c2".into(),
            tool: "bash".into(),
            summary: r#"{"command":"cargo test --workspace --all-tar"#.into(),
            verdict: Some("not run".into()),
            outcome: String::new(),
            expanded: false,
            bytes: 0,
            subject: String::new(),
            asked: false,
            scored: false,
            waiting: false,
            started: None,
            took: None,
            change: None,
            image: false,
        };
        assert_eq!(
            crate::pane::tool_subject(&cut).0,
            "cargo test --workspace --all-tar…"
        );
    }

    #[test]
    fn the_ctrl_c_hint_clears_after_two_seconds_and_never_covers_the_drawer_keys() {
        let mut s = quiet_turn();
        let t0 = std::time::Instant::now();
        s.now_override = Some(t0);
        s.on_key_at(ctrl('c'), t0);
        assert_eq!(footer_text(&s), crate::pane::CTRL_C_HINT);
        s.now_override = Some(t0 + std::time::Duration::from_millis(2_100));
        let f = footer_text(&s);
        assert!(f.contains("Enter send") && !f.contains("Ctrl-C"), "{f}");
        // A fresh first Ctrl-C with the drawer open: its keys stay.
        let t1 = t0 + std::time::Duration::from_secs(3);
        s.now_override = Some(t1);
        s.open_drawer();
        s.on_key(key(KeyCode::Tab));
        assert!(s.drawer_focus);
        s.on_key_at(ctrl('c'), t1);
        let f = footer_text(&s);
        assert!(f.contains("g close") && !f.contains("Ctrl-C"), "{f}");
    }

    #[test]
    fn the_tool_row_shows_the_command_and_the_expanded_row_the_shape_and_the_bytes_returned() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        // the rows layout (`/transcript rows`); the quiet tests set it off
        s.transcript_rows = true;
        s.begin_turn("list the files");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "bash · read")));
        let mut done = view("c1", "bash", "bash · read");
        done.bytes_returned = 33;
        s.apply(PaneEvent::ToolFinished {
            call: done,
            summary: "bash ls → exit 0, 0 bytes, 0 stderr lines".into(),
            verdict: "allow".into(),
        });
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "● bash  ls");
        s.on_key(key(KeyCode::Tab));
        s.on_key(key(KeyCode::Enter));
        let r = rows(&draw(&s, 120, 40));
        // Selected and open: `▸` (the grid's glyphs).
        let (y, _) = row_with(&r, "▸ bash  ls");
        assert!(
            r[y + 1].contains("shape read · exit 0 · 33 bytes · 0 stderr lines"),
            "{r:#?}"
        );
        assert!(!r.iter().any(|l| l.contains(" 0 bytes")), "{r:#?}");
        // A long command is cut to the width, the verdict kept.
        let mut s = PaneState::new(info(false));
        s.transcript_rows = true;
        s.begin_turn("test");
        let long = "cargo test --workspace --all-targets -- --nocapture --test-threads 1";
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", "bash · test"),
            summary: format!("bash {long} → exit 0, 10 bytes, 0 stderr lines"),
            verdict: "allow".into(),
        });
        let r = rows(&draw(&s, 60, 16));
        // A command is cut at its end, the state word kept.
        let (_, row) = row_with(&r, "● bash  cargo test");
        assert!(
            row.contains('…') && row.trim_end().ends_with("recorded"),
            "{row:?}"
        );
    }

    /// The drawer's box in `r`: its top row and left and right columns.
    #[test]
    fn the_drawer_is_a_closed_box_that_scrolls_and_highlights_its_cursor_from_the_start() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(false);
        s.on_key(key(KeyCode::Char('g')));
        // The input's frame is the one frame; the drawer is set
        // off by its card background alone.
        for (w, h) in [(120u16, 40u16), (80, 24), (60, 16)] {
            let r = rows(&draw(&s, w, h));
            let tops = r.iter().filter(|l| l.contains('╭')).count();
            assert_eq!(tops, 1, "{w}x{h}: {r:#?}");
            row_with(&r, "Tool Calls");
        }
        // 60x16: the sections start at once and the rest is `… N more`.
        let r = rows(&draw(&s, 60, 16));
        row_with(&r, "▾ Tool Calls (2)");
        let (_, more) = row_with(&r, " more");
        assert!(more.contains("… "), "{more:?}");
        // Scrolling down (the keys in the drawer) reaches the last
        // section.
        s.on_key(key(KeyCode::Tab));
        for _ in 0..6 {
            s.on_key(key(KeyCode::Down));
            let _ = draw(&s, 60, 16);
        }
        let r = rows(&draw(&s, 60, 16));
        row_with(&r, "Approval Inbox");
        // The cursor shows from the first frame, in one shade across the
        // whole header (facts included).
        let mut c = turned(false);
        c.info.color = true;
        c.on_key(key(KeyCode::Char('g')));
        assert_eq!(c.gov_at, Some(Stop::Header(Sec::Tools)));
        let b = draw(&c, 120, 40);
        let r = rows(&b);
        let (y, l) = row_with(&r, "▾ Tool Calls (2)");
        let x0 = col_of(l, "▾ Tool Calls") as u16;
        let x1 = col_of(l, "(2)") as u16;
        let shade = b[(x0, y as u16)].bg;
        assert_eq!(shade, crate::pane::BG_SELECTED);
        assert_eq!(b[(x1, y as u16)].bg, shade);
        assert_eq!(b[(x0 + 5, y as u16)].bg, shade);
    }

    #[test]
    fn an_ask_shows_the_agents_subject_on_the_strip_and_in_the_inbox() {
        let mut s = turned(true);
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a9".into(),
            subject: "bash · rm -rf build".into(),
            tool: "bash".into(),
            summary: "bash · delete".into(),
            reason: Some("policy rule 1: ask".into()),
            decision: None,
        }));
        let r = rows(&draw(&s, 120, 40));
        let (_, strip) = row_with(&r, "y allow · n deny");
        assert!(strip.contains("bash · rm -rf build"), "{strip:?}");
        assert!(!strip.contains("delete"), "{strip:?}");
        assert_eq!(s.answered("a9", false), 1);
        let t = drawer_text(&s);
        assert!(
            t.iter()
                .any(|l| l.trim() == "bash · rm -rf build · asked → blocked · you"),
            "{t:#?}"
        );
    }

    #[test]
    fn the_inbox_keeps_answered_asks_and_the_strip_offers_the_app_only_when_connected() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(true);
        s.apply(PaneEvent::ToolStarted(view("c3", "bash", "bash · read")));
        let ask = AskView {
            ask_id: "a2".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "bash · read".into(),
            reason: Some("policy rule 2: ask".into()),
            decision: None,
        };
        s.apply(PaneEvent::Ask(ask.clone()));
        // No app: `y` and `n` only, one space before them.
        for w in [120u16, 80] {
            let r = rows(&draw(&s, w, 40));
            let (_, strip) = row_with(&r, "y allow · n deny");
            assert!(!strip.contains("app"), "{strip:?}");
            assert!(!strip.contains("  y allow"), "{strip:?}");
        }
        let mut on = s.clone();
        on.info.connected = true;
        let r = rows(&draw(&on, 120, 40));
        row_with(&r, "· y allow · n deny · a ask in the app");
        // Answered here: the inbox keeps it; the call's command once known.
        assert_eq!(s.answered("a2", true), 1);
        s.apply(PaneEvent::ToolFinished {
            call: view("c3", "bash", "bash · read"),
            summary: "bash ls → exit 0, 12 bytes, 0 stderr lines".into(),
            verdict: "allow (user)".into(),
        });
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a3".into(),
            subject: String::new(),
            ..ask
        }));
        assert_eq!(s.answered("a3", false), 1);
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l.starts_with("▾ Approval Inbox"))
            .expect("inbox open");
        assert_eq!(t[at], "▾ Approval Inbox (0 · 2 answered)");
        assert_eq!(t[at + 1], "  bash · read · asked → blocked · you");
        assert_eq!(t[at + 2], "  bash · ls · asked → allowed by you");
        assert!(!t.iter().any(|l| l.contains("nothing waiting")), "{t:#?}");

        // Enter on the header opens the newest answered entry: the line
        // and the rule that asked under it; Enter again closes it.
        s.open_drawer();
        s.drawer_focus = true;
        s.gov_at = Some(Stop::Header(Sec::Inbox));
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.gov_at, Some(Stop::Answer(1)));
        let t = drawer_text(&s);
        let at = t
            .iter()
            .position(|l| l.starts_with("▾ Approval Inbox"))
            .expect("inbox open");
        assert_eq!(t[at + 1], "▾ bash · read · asked → blocked · you");
        assert_eq!(t[at + 2], "    rule 2: ask");
        assert_eq!(t[at + 3], "  bash · ls · asked → allowed by you");
        // Down reaches the older entry; Enter opens it too.
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.gov_at, Some(Stop::Answer(0)));
        s.on_key(key(KeyCode::Enter));
        let t = drawer_text(&s);
        assert!(
            t.iter()
                .any(|l| l == "▾ bash · ls · asked → allowed by you"),
            "{t:#?}"
        );
        s.on_key(key(KeyCode::Enter));
        s.on_key(key(KeyCode::Up));
        s.on_key(key(KeyCode::Enter));
        let t = drawer_text(&s);
        assert!(!t.iter().any(|l| l.contains("rule 2: ask")), "{t:#?}");
        // A closed inbox opens on Enter with its newest entry open.
        let mut c = s.clone();
        c.answers_open.clear();
        c.gov_open.retain(|x| *x != Sec::Inbox);
        c.gov_at = Some(Stop::Header(Sec::Inbox));
        c.on_key(key(KeyCode::Enter));
        let t = drawer_text(&c);
        assert!(t.iter().any(|l| l == "    rule 2: ask"), "{t:#?}");
    }

    #[test]
    fn the_keys_overlay_is_an_opaque_box_sized_to_fit_that_scrolls_when_short() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(false);
        // A transcript full of text the overlay must hide.
        for _ in 0..40 {
            s.apply(PaneEvent::Text(format!("{}\n", "X".repeat(200))));
        }
        s.on_key(key(KeyCode::Char('?')));
        assert!(s.keys_open);
        let b = draw(&s, 80, 24);
        let r = rows(&b);
        let r0 = regions_with(
            Rect::new(0, 0, 80, 24),
            false,
            footer_lines(&s, 76, Pal(false)).len() as u16,
        );
        let t = r0.transcript;
        let k = keys_rect(
            Rect::new(t.x, t.y, t.width, r0.status.y - t.y),
            s.info.shift_enter,
            s.info.hosted,
        );
        assert!(k.width < r0.transcript.width, "sized to fit");
        for y in k.y..k.bottom() {
            for x in k.x..k.right() {
                assert_ne!(b[(x, y)].symbol(), "X", "{r:#?}");
            }
        }
        assert_eq!(b[(k.x, k.y)].symbol(), "╭");
        assert_eq!(b[(k.right() - 1, k.bottom() - 1)].symbol(), "╯");
        // 80x24: the six first; the rest a scroll away.
        for (key, what) in KEYS_FIRST {
            row_with(&r, key);
            row_with(&r, what);
        }
        assert!(!r.iter().any(|l| l.contains("Ctrl-G")), "{r:#?}");
        // 60x16: what fits, then `… N more`; Down scrolls to the rest.
        let r = rows(&draw(&s, 60, 16));
        let (_, more) = row_with(&r, " more · ↑/↓ scroll");
        assert!(more.contains("… "), "{more:?}");
        assert!(!r.iter().any(|l| l.contains("end the session")), "{r:#?}");
        for _ in 0..KEYS_FIRST.len() + KEYS.len() + 9 {
            s.on_key(key(KeyCode::Down));
        }
        assert!(s.keys_open);
        let r = rows(&draw(&s, 60, 16));
        // The last rows: the app (no steps).
        assert!(!r.iter().any(|l| l.contains("perceive")), "{r:#?}");
        row_with(&r, STANDALONE);
        row_with(&r, " above · ↑/↓ scroll");
    }

    #[test]
    fn the_setup_card_lists_the_same_providers_collapsed_and_open() {
        let none = env_none();
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let mut card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        let text = |card: &crate::setup::SetupCard| -> Vec<String> {
            setup_lines(card, 200, Pal(false))
                .iter()
                .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
                .collect()
        };
        let fams = crate::choices::setup_families();
        assert!(fams.iter().any(|f| f.label == "OpenAI"));
        let collapsed = text(&card).join("\n");
        for f in &fams {
            assert!(collapsed.contains(f.label), "{} in {collapsed}", f.label);
        }
        assert!(collapsed.contains("provider  [Anthropic]"), "{collapsed}");
        card.field = crate::setup::Field::Provider;
        let open = text(&card);
        for f in &fams {
            row_with(&open, f.label);
        }
        // The intro wraps to a narrow tile rather than cutting its end.
        let narrow: Vec<String> = setup_lines(&card, 60, Pal(false))
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        assert!(narrow[0].width() <= 60, "{narrow:#?}");
        assert!(narrow[1].ends_with("saves only the choice"), "{narrow:#?}");
        // `/model`'s picker: only what this build runs.
        assert!(
            crate::pane::Picker::new("claude-sonnet-5")
                .rows
                .iter()
                .all(|r| r.runnable)
        );
    }

    #[test]
    fn effort_letters_jump_to_a_level() {
        let mut s = PaneState::new(info(false));
        s.totals.effort_maps = 0b1111;
        s.open_effort_list();
        s.on_key(key(KeyCode::Char('h')));
        assert_eq!(s.list.as_ref().unwrap().selected().unwrap().key, "high");
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/effort high".into())
        );
        s.open_effort_list();
        for c in "ma".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(s.list.as_ref().unwrap().selected().unwrap().key, "max");
        s.on_key(key(KeyCode::Backspace));
        s.on_key(key(KeyCode::Backspace));
        s.on_key(key(KeyCode::Char('l')));
        assert_eq!(s.list.as_ref().unwrap().selected().unwrap().key, "low");
    }

    #[test]
    fn the_context_reading_comes_from_the_loop_and_marks_an_estimate() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.info.window = 1_000_000;
        s.begin_turn("hi");
        s.apply(PaneEvent::Status(StatusLine {
            turn: 1,
            model: "claude-sonnet-5".into(),
            context_tokens: 3_000,
            context_estimated: true,
            ..StatusLine::default()
        }));
        // The status line keeps the share; the tokens are in the drawer.
        let st = status_line_text(&s, 116);
        assert!(st.contains("context [..........] 0% of 1M"), "{st}");
        let t = drawer_text(&s);
        assert!(
            t.iter()
                .any(|l| l.starts_with("▸ Context & Cost") && l.contains("~3k of 1M")),
            "{t:#?}"
        );
        // Measured by the provider: no `~`.
        s.apply(PaneEvent::Status(StatusLine {
            turn: 1,
            context_tokens: 412_000,
            ..StatusLine::default()
        }));
        let st = status_line_text(&s, 116);
        assert!(st.contains("context [#####.....] 41%"), "{st}");
        let t = drawer_text(&s);
        assert!(
            t.iter()
                .any(|l| l.starts_with("▸ Context & Cost") && l.contains("412k of 1M")),
            "{t:#?}"
        );
        assert_eq!(govrun_core::tokens_k(1_000_000), "1M");
    }

    #[test]
    fn the_header_and_footer_show_llm_plus_decision() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::Totals(crate::observer::Totals {
            model: "claude-haiku-4-5".into(),
            ..Default::default()
        }));
        s.decision = Some("jev-latest".into());
        let r = rows(&draw(&s, 120, 40));
        assert_eq!(head_of(&r[0]), "◆ GovRun 0.1.0 · harness by SecureVector");
        assert!(
            footer_model(&s).starts_with("claude-haiku-4-5 + jev · "),
            "{}",
            footer_model(&s)
        );
        assert!(
            r.iter()
                .any(|l| l.contains("claude-haiku-4-5 + jev · watch only")),
            "{r:#?}"
        );
        s.decision = Some("gpt-6-luna".into());
        assert!(footer_model(&s).starts_with("claude-haiku-4-5 + luna · "));
        // The drawer lists DECISIONS while one is picked, after Context.
        let t = drawer_text(&s);
        let at = |w: &str| t.iter().position(|l| l.contains(w)).unwrap_or(usize::MAX);
        assert!(
            at("Context & Cost") < at("Decisions (gpt-6-luna · 0 calls)"),
            "{t:#?}"
        );
        assert!(at("Decisions") < at("Egress"), "{t:#?}");
        s.push_decision(crate::pane::DecisionRow {
            purpose: "decision test".into(),
            answer: "is_ok yes".into(),
            confidence: Some(0.9),
            latency_ms: 12,
            cost_micro: 4,
        });
        assert!(
            drawer_text(&s)
                .iter()
                .any(|l| l.contains("Decisions (gpt-6-luna · 1 call)"))
        );
        // Off: the LLM alone again, and no section.
        s.decision = None;
        s.decisions.clear();
        let r = rows(&draw(&s, 120, 40));
        assert_eq!(head_of(&r[0]), "◆ GovRun 0.1.0 · harness by SecureVector");
        assert!(!drawer_text(&s).iter().any(|l| l.contains("Decisions")));
    }

    #[test]
    fn the_decisions_header_says_review_is_on() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.decision = Some("jev-latest".into());
        s.decision_review = true;
        for _ in 0..3 {
            s.push_decision(crate::pane::DecisionRow {
                purpose: "agent".into(),
                answer: "yes".into(),
                confidence: Some(0.9),
                latency_ms: 12,
                cost_micro: 4,
            });
        }
        // Review on: the consultations and the steps held this session,
        // in place of the call count.
        s.decision_review_counts = (14, 3);
        assert!(
            drawer_text(&s)
                .iter()
                .any(|l| l.contains("Decisions (jev-latest · review on · 14 asked · 3 held)")),
            "{:#?}",
            drawer_text(&s)
        );
        s.decision_review = false;
        assert!(
            drawer_text(&s)
                .iter()
                .any(|l| l.contains("Decisions (jev-latest · 3 calls)"))
        );
    }

    #[test]
    fn the_header_is_name_version_byline_and_only_a_waiting_pill() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let r = rows(&draw(&PaneState::new(info(false)), 120, 40));
        assert_eq!(head_of(&r[0]), "◆ GovRun 0.1.0 · harness by SecureVector");
        // Narrow, the byline shortens, then goes, then the version.
        let r = rows(&draw(&PaneState::new(info(false)), 44, 16));
        assert_eq!(head_of(&r[0]), "◆ GovRun 0.1.0 · harness by SecureVector");
        let (l, _) = header_spans(&PaneState::new(info(false)), 20, Pal(false));
        let l: String = l.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(l, "◆ GovRun 0.1.0");
        let (l, _) = header_spans(&PaneState::new(info(false)), 10, Pal(false));
        let l: String = l.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(l, "◆ GovRun");
        // The app's state is in `?`, not the header, connected or not.
        let mut i = info(false);
        i.connected = true;
        let r = rows(&draw(&PaneState::new(i), 120, 40));
        assert!(
            !r[0].contains("app") && !r[0].contains("standalone"),
            "{:?}",
            r[0]
        );
        let mut k = PaneState::new(info(false));
        k.on_key(key(KeyCode::Char('?')));
        let r = rows(&draw(&k, 120, 40));
        row_with(&r, STANDALONE);
        // An ask waiting: the pill on the right, and nothing else there.
        let mut s = turned(true);
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        let r = rows(&draw(&s, 120, 40));
        assert!(r[0].trim_end().ends_with("1 waiting"), "{:?}", r[0]);
        let (l, rr) = header_spans(&s, 116, Pal(false));
        assert_eq!(rr.len(), 1);
        let left: String = l.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(left, "◆ GovRun 0.1.0 · harness by SecureVector");
    }

    #[test]
    fn alone_below_the_floor_the_note_sits_apart_and_each_footer_row_is_one_row() {
        let mut i = info(false);
        i.window = 1_000_000;
        let mut s = PaneState::new(i);
        s.opening_note =
            Some("window 80x24 · the full view needs 120x30 · showing the harness alone".into());
        let r = rows(&draw(&s, 80, 24));
        let (ny, _) = row_with(&r, "the full view needs");
        // One blank row between the welcome card and the muted note.
        assert!(r[ny - 1].trim().is_empty(), "{r:#?}");
        assert!(!r[ny - 2].trim().is_empty(), "{r:#?}");
        // Standalone the hints never push facts off the row: the model, the
        // mode, the count, the context and the spend keep one row, and the
        // hints take the row under it, whole.
        let (fy, _) = row_with(&r, "claude-sonnet-5 · watch only · 0 recorded · context");
        let (hy, _) = row_with(&r, "Enter send   / commands   ? keys");
        assert_eq!(hy, fy + 1, "{r:#?}");
        // Narrower than the hints: whole hints drop from the end.
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|x| x.content.as_ref())
                .collect::<String>()
        };
        // The facts wrap onto a second row, the hints take a third.
        let f = footer_lines(&s, 30, Pal(false));
        assert_eq!(f.len(), 3, "{f:#?}");
        let hints = text(&f[2]);
        assert!(hints.width() <= 30, "{hints:?}");
        assert!(hints.trim_end().ends_with("commands"), "{hints:?}");
        assert!(!hints.contains('?'), "{hints:?}");
    }

    #[test]
    fn the_refresh_tokens_hold_no_dim_one_accent_bands_and_plain_mode_words() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use crate::pane::{BG_CARD, BG_SELECTED};
        use ratatui::style::Modifier;
        let colour = |mut s: PaneState| {
            s.info.color = true;
            s
        };
        // No `dim` on any screen: welcome, a turn, the drawer, the
        // palette, the keys overlay.
        let mut screens = vec![colour(PaneState::new(info(false))), colour(turned(true))];
        let mut drawer = colour(turned(false));
        drawer.on_key(key(KeyCode::Char('g')));
        screens.push(drawer.clone());
        let mut palette = colour(turned(false));
        palette.list = Some(crate::choices::palette(""));
        screens.push(palette.clone());
        let mut keys = colour(turned(false));
        keys.on_key(key(KeyCode::Char('?')));
        screens.push(keys);
        for s in &screens {
            let b = draw(s, 120, 40);
            for c in b.content() {
                assert!(
                    !c.modifier.contains(Modifier::DIM),
                    "dim at {:?}",
                    c.symbol()
                );
                assert!(!c.modifier.contains(Modifier::ITALIC));
            }
        }
        // Only the face's visor has a background; the wordmark is bold in
        // the accent, the byline plain, the mode (on the row under the
        // input) secondary.
        let s = colour(PaneState::new(info(false)));
        let b = draw(&s, 120, 40);
        let r = rows(&b);
        let (my, mrow) = row_with(&r, "watch only");
        let x = col_of(mrow, "watch only") as u16;
        assert_eq!(b[(x, my as u16)].bg, Color::Reset, "no pill for the mode");
        assert_eq!(b[(x, my as u16)].fg, SECONDARY);
        let wm_x = col_of(&r[1], "█▀▀") as u16;
        for y in 0..4u16 {
            for x in wm_x..120u16 {
                assert_eq!(b[(x, y)].bg, Color::Reset, "block not painted at {x},{y}");
            }
        }
        assert!(b[(wm_x, 1)].modifier.contains(Modifier::BOLD));
        assert!(!b[(wm_x + 28, 3)].modifier.contains(Modifier::BOLD));
        // The status line: facts in the secondary colour, muted dots.
        let t = colour(turned(false));
        let b = draw(&t, 120, 40);
        let r = rows(&b);
        let (y, st) = row_with(&r, "% of 200k");
        let cx = col_of(st, "context") as u16;
        assert_eq!(
            b[(cx, y as u16)].fg,
            context_bar_span(&t, Pal(true)).unwrap().style.fg.unwrap()
        );
        let dx = col_of(st, " · context") as u16 + 1;
        assert_eq!(b[(dx, y as u16)].fg, MUTED);
        assert!(st.contains("% of 200k · $0.12"), "{st:?}");
        // The footer: bold keys in the text tone, muted words, three spaces apart.
        let (fy, foot) = row_with(&r, "Enter send   / commands");
        let kx = col_of(foot, "Enter") as u16;
        let wx = col_of(foot, "send") as u16;
        assert_eq!(b[(kx, fy as u16)].fg, TEXT);
        assert!(b[(kx, fy as u16)].modifier.contains(Modifier::BOLD));
        assert_eq!(b[(wx, fy as u16)].fg, MUTED);
        assert!(!b[(wx, fy as u16)].modifier.contains(Modifier::BOLD));
        let (sy, srow) = row_with(&r, "claude-sonnet-5");
        let mx = col_of(srow, "claude-sonnet-5") as u16;
        assert_eq!(b[(mx, sy as u16)].fg, SECONDARY);
        // The drawer: BG_CARD under it; the selected header one BG_SELECTED
        // band with its marker bold in the accent.
        let b = draw(&drawer, 120, 40);
        let r = rows(&b);
        let (y, l) = row_with(&r, "Tool Calls");
        let lx = col_of(l, "▾ Tool Calls") as u16;
        assert_eq!(b[(lx, y as u16)].bg, BG_SELECTED);
        assert_eq!(b[(lx, y as u16)].fg, TEXT);
        assert!(b[(lx, y as u16)].modifier.contains(Modifier::BOLD));
        let (gy, g) = row_with(&r, "Governance");
        assert_eq!(b[(col_of(g, "Governance") as u16, gy as u16)].bg, BG_CARD);
        // A list's selected row: `▸` in the accent on the band, to the edge.
        let b = draw(&palette, 120, 40);
        let r = rows(&b);
        let (y, l) = r
            .iter()
            .enumerate()
            .find(|(_, l)| l.contains("▸ /"))
            .expect("a selected palette row");
        let mx = l.find("▸").map(|i| l[..i].chars().count()).unwrap() as u16;
        assert_eq!(b[(mx, y as u16)].fg, TEXT);
        assert_eq!(b[(mx, y as u16)].bg, BG_SELECTED);
        assert_eq!(b[(mx + 10, y as u16)].bg, BG_SELECTED);
        assert!(!r.iter().any(|l| l.contains("####")), "one-row wordmark");
    }

    #[test]
    fn a_selected_row_cut_to_two_columns_splits_on_characters() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for w in [1usize, 2, 3] {
            let text = fit("▸ /model  pick a model", w);
            let spans = lead_spans(&text);
            let joined: String = spans.iter().map(|x| x.content.as_ref()).collect();
            assert_eq!(joined, text);
        }
        let spans = lead_spans("▸ /model");
        assert_eq!(
            (spans[0].content.as_ref(), spans[1].content.as_ref()),
            ("▸ ", "/model")
        );
        // A disabled selected row keeps its muted words on the band.
        let mut s = PaneState::new(info(false));
        s.info.color = true;
        s.list = Some(crate::choices::palette(""));
        let l = s.list.as_mut().unwrap();
        let at = l.at;
        l.rows[at].enabled = false;
        let lines = list_lines(s.list.as_ref().unwrap(), 2, 10, Pal(true));
        assert!(!lines.is_empty());
        let lines = list_lines(s.list.as_ref().unwrap(), 60, 10, Pal(true));
        let sel = lines
            .iter()
            .find(|l| l.spans.first().is_some_and(|x| x.content.starts_with('▸')))
            .expect("selected row");
        assert_eq!(sel.spans[1].style.fg, Some(MUTED));
        assert_eq!(sel.spans[1].style.bg, Some(crate::pane::BG_SELECTED));
    }

    #[test]
    fn the_drawer_footer_keeps_g_close_and_drops_the_turn_keys_first() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|x| x.content.as_ref())
                .collect::<String>()
        };
        for hosted in [true, false] {
            let mut i = info(false);
            i.hosted = hosted;
            let mut s = PaneState::new(i);
            s.on_key(key(KeyCode::Char('g')));
            assert!(s.drawer);
            s.on_key(key(KeyCode::Tab));
            assert!(s.drawer_focus);
            let all = text(&footer_lines(&s, 116, Pal(false))[0]);
            assert!(
                all.ends_with("↑/↓ move   Enter open   Tab back   g close"),
                "{all:?}"
            );
            for w in [79usize, 59, 40] {
                let f = footer_lines(&s, w, Pal(false));
                let all: String = f.iter().map(text).collect::<Vec<_>>().join("\n");
                assert!(all.contains("g close"), "{w} hosted={hosted}: {all:?}");
                for l in &f {
                    assert!(text(l).width() <= w, "{w}: {all:?}");
                }
                // Short of room, `Enter open` goes first.
                // (The status line's name takes room from 50 columns.)
                if !all.contains("Enter open") {
                    assert!(all.contains("↑/↓ move") || w < 60, "{w}: {all:?}");
                }
            }
        }
        // Outside the drawer the last hint still goes first.
        let mut right = vec![
            Span::raw("a"),
            Span::raw(" x"),
            Span::raw(" · "),
            Span::raw("b"),
            Span::raw(" y"),
        ];
        drop_hint(&mut right, false);
        assert_eq!(right.len(), 2);
        let mut right = vec![
            Span::raw("↑/↓"),
            Span::raw(" move"),
            Span::raw("   "),
            Span::raw("Enter"),
            Span::raw(" open"),
            Span::raw("   "),
            Span::raw("g"),
            Span::raw(" close"),
        ];
        drop_hint(&mut right, true);
        let t: String = right.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(t, "↑/↓ move   g close");
    }

    #[test]
    fn the_palette_has_four_groups_every_command_and_a_fuzzy_match() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use crate::slash::{COMMANDS, PALETTE_GROUPS};
        let l = crate::choices::palette("");
        let heads: Vec<&str> = l
            .rows
            .iter()
            .filter(|r| r.header)
            .map(|r| r.label.as_str())
            .collect();
        assert_eq!(heads, ["Start", "See", "Manage", "Leave"]);
        // Every command in exactly one group, none invented.
        let listed: Vec<&str> = PALETTE_GROUPS
            .iter()
            .flat_map(|(_, c)| c.iter().copied())
            .collect();
        for (c, _) in COMMANDS {
            assert_eq!(listed.iter().filter(|x| *x == c).count(), 1, "{c}");
        }
        assert_eq!(listed.len(), COMMANDS.len());
        // Drawn: the group names, the rows under them with their help.
        let mut s = PaneState::new(info(false));
        s.list = Some(crate::choices::palette(""));
        let r = rows(&draw(&s, 120, 40));
        let (sy, _) = row_with(&r, "Start");
        let (my, _) = row_with(&r, "▸ /model");
        assert_eq!(my, sy + 1, "{r:#?}");
        row_with(&r, "/cost");
        row_with(&r, "tokens and spend this session");
        // Fuzzy on the name: `cmp` finds /compact, the group header with it.
        let l = crate::choices::palette("cmp");
        let shown: Vec<&str> = l
            .visible()
            .iter()
            .map(|i| l.rows[*i].label.as_str())
            .collect();
        assert_eq!(shown, ["Manage", "/compact"]);
        assert_eq!(l.selected().unwrap().key, "/compact");
        // An exact name wins over a longer one it starts: `mode` and
        // `/mode` pick /mode, never /model.
        for f in ["mode", "/mode"] {
            let l = crate::choices::palette(f);
            assert_eq!(l.selected().unwrap().key, "/mode", "{f}");
        }
        let mut m = PaneState::new(info(false));
        m.list = Some(crate::choices::palette(""));
        for c in "mode".chars() {
            m.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            PaneAction::Slash("/mode".into())
        );
        // Nothing matches: nothing selected, Enter leaves it open.
        let z = crate::choices::palette("zzz");
        assert!(z.selected().is_none());
        let mut s = PaneState::new(info(false));
        s.list = Some(crate::choices::palette(""));
        for c in "zzz".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(s.on_key(key(KeyCode::Enter)), PaneAction::None);
        assert!(s.list.is_some());
        assert!(crate::list::fuzzy_match("/precedent", "prc"));
        assert!(!crate::list::fuzzy_match("/cost", "tsoc"));
    }

    #[test]
    fn a_hosted_tile_at_120_columns_keeps_the_note_and_no_blank_band() {
        let mut i = info(false);
        i.hosted = true;
        i.window = 1_000_000;
        let s = PaneState::new(i);
        // A 120x30 view's tile is about 83x24; the pane alone at 120x30 too.
        for (w, h) in [(83u16, 24u16), (120, 30)] {
            let r = rows(&draw(&s, w, h));
            let (ny, _) = row_with(&r, "GovRun");
            let (dy, _) = row_with(&r, "detection off");
            // Name, byline, claim, one blank, hints, what GovRun is, note:
            // no other gap. The mascot block adds its session
            // line and puts the blank under the hint.
            let rows_to_note = if mascot_block_shows(&s, Rect::new(0, 0, w, h)) {
                7
            } else {
                6
            };
            assert_eq!(dy, ny + rows_to_note, "{w}x{h}: {r:#?}");
            // The block's own rows beside the face are blank by design.
            let from = if mascot_block_shows(&s, Rect::new(0, 0, w, h)) {
                ny + MASCOT_MIN_ROWS as usize
            } else {
                ny
            };
            let blanks = (from..=dy)
                .filter(|y| {
                    let wm = col_of(&r[ny], "GovRun");
                    r[*y].chars().skip(wm).collect::<String>().trim().is_empty()
                })
                .count();
            assert_eq!(blanks, 1, "{w}x{h}: {r:#?}");
        }
        // Narrow tile: the short note, never a cut one; with the launcher
        // on and no room for the hints, the note stays when it fits.
        let lines = bare_welcome(&s, 44, 8, None, Pal(false));
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert!(
            text.iter()
                .any(|l| l.trim() == govrun_tui::brand::DETECTION_OFF_INSTALL_SHORT),
            "{text:#?}"
        );
        let mut on = s.clone();
        on.info.launcher = true;
        let lines = bare_welcome(&on, 20, 5, None, Pal(false));
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert!(text.iter().any(|l| l.contains("detection")), "{text:#?}");
    }

    #[test]
    fn the_transcript_has_no_guide_line_and_context_names_it() {
        let mut s = turned(false);
        s.items.insert(
            0,
            Item::Note(
                govrun_agent::NoteKind::Guide,
                ".govrun/brief.md · 336 tokens".into(),
            ),
        );
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("brief.md")), "{r:#?}");
        assert!(!r.iter().any(|l| l.contains("guide ·")), "{r:#?}");
        let mut h = s.clone();
        h.info.hosted = true;
        let r = rows(&draw(&h, 80, 30));
        assert!(!r.iter().any(|l| l.contains("brief.md")), "{r:#?}");
    }

    #[test]
    fn a_plain_exit_draws_the_last_frame_without_the_palette() {
        let mut s = PaneState::new(info(false));
        s.list = Some(crate::choices::palette(""));
        assert!(s.list.is_some());
        let r = rows(&draw(&s, 80, 24));
        assert!(r.iter().any(|l| l.contains("tokens and spend")), "{r:#?}");
        assert!(s.close_overlays_for_exit());
        let r = rows(&draw(&s, 80, 24));
        assert!(!r.iter().any(|l| l.contains("tokens and spend")), "{r:#?}");
        // Nothing open: no second draw.
        assert!(!s.close_overlays_for_exit());
    }

    /// The footer's last row: over the blank notice row when
    /// one is drawn.
    fn footer_row(s: &PaneState, w: u16, h: u16) -> String {
        let r = rows(&draw(s, w, h));
        let one = footer_lines(s, (w - 2 * GUTTER) as usize, Pal(false)).len() == 1;
        let blank = notice_row_text(s, (w - 2 * GUTTER) as usize, h).is_some_and(|t| t.is_empty());
        r[h as usize - 1 - usize::from(one && blank)].clone()
    }

    #[test]
    fn hosted_keeps_one_status_line_and_a_compact_welcome_and_g_still_opens_the_drawer() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut i = info(false);
        i.hosted = true;
        i.window = 1_000_000;
        let mut s = PaneState::new(i);
        for (w, h) in [(80u16, 24u16), (60, 20)] {
            let r = rows(&draw(&s, w, h));
            // The same bare welcome as alone: name, byline, model line,
            // one hint line; no command list, no window, no brief.
            let (ny, _) = row_with(&r, "GovRun");
            let (hy, _) = row_with(&r, govrun_tui::HARNESS_BY);
            let (my, model) = row_with(&r, "type a task and press Enter");
            // The name and the byline share the title row.
            assert!(ny <= hy && hy < my, "{r:#?}");
            assert!(
                !model.contains("window") && !model.contains("brief"),
                "{model:?}"
            );
            row_with(&r, "type a task and press Enter");
            assert!(!r.iter().any(|l| l.contains("/learn")), "{r:#?}");
            // One row under the input: model and count; the context and
            // the spend give way to the hints.
            row_with(&r, "0 recorded");
            assert!(!r.iter().any(|l| l.contains("cache")), "{r:#?}");
            // No header bar: the view's header and the tile's title carry
            // the name.
            assert!(!r.iter().any(|l| l.contains("◆ GovRun")), "{r:#?}");
            assert!(!r.iter().any(|l| l.contains(STANDALONE)), "{r:#?}");
            // The one row: model and count, whole hints dropping from the
            // end where the row is short.
            let (fy, foot) = row_with(&r, "Enter send");
            assert!(foot.contains("claude-sonnet") && fy > my, "{r:#?}");
            // The welcome starts on the first row.
            assert!(!r[0].trim().is_empty(), "{r:#?}");
        }
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer);
        let r = rows(&draw(&s, 80, 24));
        row_with(&r, "Tool Calls");
        s.on_key(key(KeyCode::Esc));
        s.on_key(key(KeyCode::Char('?')));
        assert!(s.keys_open);
        // In a tile the keys name the one that shows the agents.
        let r = rows(&draw(&s, 100, 40));
        let (_, row) = row_with(&r, "Ctrl-G");
        assert!(row.contains("agents"), "{r:#?}");
    }

    #[test]
    fn the_opening_note_sits_under_the_welcome_until_the_first_turn() {
        let note = "window 90x26 · the full view needs 100x30 · showing the harness alone";
        for hosted in [false, true] {
            let mut i = info(false);
            i.hosted = hosted;
            let mut s = PaneState::new(i);
            // No note: nothing under the welcome names the window.
            let r = rows(&draw(&s, 100, 30));
            assert!(!r.iter().any(|l| l.contains("full view")), "{r:#?}");
            s.opening_note = Some(note.to_string());
            for (w, h) in [(100u16, 30u16), (80, 24)] {
                let r = rows(&draw(&s, w, h));
                let (ny, _) = row_with(&r, "window 90x26 · the full view needs");
                // Under the welcome's byline, never above it (under the
                // mascot block's wordmark row from 80x30).
                let anchor = if mascot_block_shows(&s, Rect::new(0, 0, w, h)) {
                    "◆ GovRun"
                } else {
                    govrun_tui::HARNESS_BY
                };
                let (my, _) = row_with(&r, anchor);
                assert!(ny > my, "{w}x{h} hosted={hosted}: {r:#?}");
                assert_eq!(r.iter().filter(|l| l.contains("full view")).count(), 1);
            }
            // Under 80 columns: the short form, never a cut sentence.
            let r = rows(&draw(&s, 60, 20));
            row_with(&r, "needs 100x30 · harness alone");
            assert!(!r.iter().any(|l| l.contains("full view")), "{r:#?}");
            // Gone once the first turn starts.
            s.begin_turn("hello");
            let r = rows(&draw(&s, 100, 30));
            assert!(!r.iter().any(|l| l.contains("full view")), "{r:#?}");
        }
    }

    #[test]
    fn the_footer_stays_one_row_dropping_hints_from_the_end() {
        let mut i = info(false);
        i.hosted = true;
        i.window = 1_000_000;
        let s = PaneState::new(i);
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|x| x.content.as_ref())
                .collect::<String>()
        };
        // A 120x40 view's tile: 79 columns inside the gutters; all three.
        let f = footer_lines(&s, 81, Pal(false));
        assert_eq!(f.len(), 1, "{f:#?}");
        let t = text(&f[0]);
        // The face, the model and the count fit beside the hints.
        assert!(
            t.starts_with(&format!("{FACE}claude-sonnet-5 · watch only")),
            "{t:?}"
        );
        assert!(t.ends_with("Enter send   / commands   ? keys"), "{t:?}");
        // Narrower than the hints and a few model columns: whole hints
        // drop from the end, still one row.
        let f = footer_lines(&s, 40, Pal(false));
        assert_eq!(f.len(), 1, "{f:#?}");
        let t = text(&f[0]);
        assert!(t.ends_with("Enter send"), "{t:?}");
        assert!(t.width() <= 40, "{t:?}");
        let f = footer_lines(&s, 28, Pal(false));
        assert_eq!(f.len(), 1, "{f:#?}");
        assert!(text(&f[0]).starts_with(FACE));
        // The tile at 120x40 draws the model line and the hints on one row.
        let r = rows(&draw(&s, 85, 36));
        // Over the blank notice row.
        let foot = &r[34];
        assert!(
            foot.contains("claude-sonnet-5 · watch only") && foot.contains("Enter send"),
            "{r:#?}"
        );
    }

    #[test]
    fn a_hosted_tile_keeps_the_guardian_compact_and_drops_it_below_five_rows() {
        let mut i = info(false);
        i.hosted = true;
        i.mascot = true;
        i.window = 1_000_000;
        let s = PaneState::new(i);
        let area = Rect::new(0, 0, 100, 30);
        let at = |w: usize, room: usize| {
            bare_welcome(
                &s,
                w,
                room,
                welcome_bot_scale(&s, area, w, room),
                Pal(false),
            )
        };
        let roomy = at(100, 24);
        let tall = at(100, 22);
        let narrow = at(80, 30);
        let twelve = at(100, 12);
        let short = at(100, 2);
        let large_rows = 7;
        // The face is centred on the text block, which sets the height.
        let welcome_rows = 7;
        assert_eq!(roomy.len(), large_rows, "{roomy:#?}");
        assert_eq!(tall.len(), welcome_rows, "{tall:#?}");
        assert_eq!(narrow.len(), welcome_rows, "{narrow:#?}");
        assert_eq!(twelve.len(), welcome_rows, "{twelve:#?}");
        let text =
            |ls: &Vec<Line<'static>>| -> Vec<String> { ls.iter().map(|l| l.to_string()).collect() };
        // No bot: the text alone, from the first row.
        let c = text(&short);
        assert!(c[0].starts_with(govrun_tui::PRODUCT), "{c:#?}");
        assert!(!c.iter().any(|l| l.contains("claude-sonnet-5")), "{c:#?}");
        // The face fills the 2nd to 5th rows of the seven-row text block; the
        // claim line sits on the 2nd, beside the antennae.
        let r = text(&roomy);
        let at = r.iter().position(|l| l.contains("GovRun")).unwrap();
        assert_eq!(at, 0, "{r:#?}");
        for (row, face) in r[1..5].iter().zip(0..4) {
            assert!(
                row.starts_with(
                    compact_welcome_face_row(face, REST, Pal(false))
                        .to_string()
                        .as_str()
                ),
                "{r:#?}"
            );
        }
        assert!(r[0].starts_with("             "), "{r:#?}");
        assert!(r[5].starts_with("             "), "{r:#?}");
        assert!(r[6].starts_with("             "), "{r:#?}");
        assert!(r[1].contains(govrun_tui::WELCOME_LINE_SHORT), "{r:#?}");
        // A 120x30 view's tile (about 83x24 inside, 18 rows of room): the
        // compact Guardian and seven rows of welcome text.
        let tile = bare_welcome(&s, 79, 18, welcome_bot_scale(&s, area, 79, 18), Pal(false));
        assert_eq!(tile.len(), welcome_rows, "{tile:#?}");
    }

    #[test]
    fn the_approval_strip_puts_the_keys_in_one_column_and_the_footer_says_y_and_n() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(true);
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            tool: "bash".into(),
            summary: "bash · read".into(),
            subject: "bash · ls".into(),
            reason: None,
            decision: None,
        }));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let r = rows(&draw(&s, w, h));
            let (ay, allow) = row_with(&r, "▸ allow");
            let deny = &r[ay + 1];
            assert!(deny.contains("deny"), "{r:#?}");
            let y = allow.find("  y").expect("y");
            let n = deny.find("  n").expect("n");
            assert_eq!(
                allow[..y].chars().count(),
                deny[..n].chars().count(),
                "{allow:?} / {deny:?}"
            );
            // The footer's last row; a blank notice row may sit under it.
            let foot = r.iter().rev().find(|l| !l.trim().is_empty()).unwrap();
            assert!(foot.contains("y allow   n deny   ? keys"), "{foot:?}");
            assert!(!foot.contains("Enter send"), "{foot:?}");
        }
        s.input = "later".into();
        assert!(footer_row(&s, 120, 40).contains("Enter send"));
    }

    #[test]
    fn the_drawer_scrolls_to_its_last_line_and_the_marker_goes_at_the_end() {
        for (w, h) in [(80u16, 20u16), (60, 13)] {
            let mut s = turned(true);
            s.apply(PaneEvent::Ask(AskView {
                ask_id: "a1".into(),
                tool: "bash".into(),
                summary: "bash · read".into(),
                subject: "bash · rm -rf build".into(),
                reason: None,
                decision: None,
            }));
            for i in 0..3 {
                s.resolved.push(crate::pane::Resolved {
                    tool: "bash".into(),
                    summary: format!("bash · ls {i}"),
                    call: None,
                    allowed: true,
                    scored: false,
                    rule: None,
                });
            }
            s.open_drawer();
            s.drawer_focus = true;
            draw(&s, w, h);
            // Down to the end: every row, then no marker.
            for _ in 0..40 {
                s.on_key(key(KeyCode::Down));
                draw(&s, w, h);
            }
            let r = rows(&draw(&s, w, h));
            assert!(!r.iter().any(|l| l.contains(" more")), "{w}x{h}: {r:#?}");
            row_with(&r, "bash · ls 0 · asked → allowed by you");
            // End does the same from the top.
            s.drawer_scroll = 0;
            s.gov_at = None;
            let r = rows(&draw(&s, w, h));
            assert!(r.iter().any(|l| l.contains(" more")), "{w}x{h}: {r:#?}");
            s.on_key(key(KeyCode::End));
            let r = rows(&draw(&s, w, h));
            assert!(!r.iter().any(|l| l.contains(" more")), "{w}x{h}: {r:#?}");
            row_with(&r, "bash · ls 0 · asked → allowed by you");
        }
    }

    #[test]
    fn every_footer_has_four_hints_at_most_and_drawer_headers_drop_whole_facts() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use crate::list::ListKind;
        let count = |spans: Vec<Span<'static>>| {
            spans
                .iter()
                .map(|x| x.content.as_ref())
                .collect::<String>()
                .split("  ")
                .filter(|x| !x.trim().is_empty())
                .count()
        };
        let mut s = turned(false);
        assert!(count(footer_spans(&s, Pal(false))) <= MAX_HINTS);
        for l in [
            crate::choices::model_list("claude-sonnet-5", None, false, ""),
            crate::choices::mode_list(false),
            crate::choices::palette(""),
        ] {
            assert!(list_hints(&l).len() <= MAX_HINTS, "{:?}", l.kind);
            let is_model = matches!(l.kind, ListKind::Model { .. });
            s.open_list(l);
            if is_model {
                assert_eq!(count(footer_spans(&s, Pal(false))), 4);
            }
        }
        s.list = None;
        s.open_picker();
        assert!(count(footer_spans(&s, Pal(false))) <= MAX_HINTS);
        s.picker = None;
        s.open_drawer();
        assert!(count(footer_spans(&s, Pal(false))) <= MAX_HINTS);
        // Headers: whole facts drop from the end, none cut mid-word.
        assert_eq!(
            fit_facts("claude-sonnet-5 · $0.00 · 82k of 200k", 24),
            "claude-sonnet-5 · $0.00"
        );
        assert_eq!(fit_facts("claude-sonnet-5 · $0.00", 10), "");
        for w in [30usize, 40, 60] {
            let t: Vec<String> = drawer_lines(&s, w, 40, Pal(false))
                .0
                .iter()
                .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
                .collect();
            for l in t
                .iter()
                .filter(|l| l.starts_with('▸') || l.starts_with('▾'))
            {
                assert!(!l.contains('…'), "{w}: {l:?}");
                assert!(l.width() <= w, "{w}: {l:?}");
            }
        }
        // The setup card's keys: four at most on every row.
        let none = env_none();
        let env = crate::setup::Env {
            var: &none,
            ollama: false,
        };
        let mut card = crate::setup::SetupCard::new(&crate::setup::Choice::default(), &env);
        for f in [
            crate::setup::Field::Provider,
            crate::setup::Field::Key,
            crate::setup::Field::Model,
        ] {
            card.field = f;
            assert!(setup_hints(&card).len() <= MAX_HINTS, "{f:?}");
            card.provider = crate::setup::Provider::Ollama;
            assert!(setup_hints(&card).len() <= MAX_HINTS, "{f:?} ollama");
        }
    }

    #[test]
    fn the_keys_overlay_says_the_newline_once_and_stays_above_the_status_line() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        assert!(KEYS.iter().any(|(_, w)| *w == "newline (or Ctrl-J)"));
        let mut s = turned(false);
        s.on_key(key(KeyCode::Char('?')));
        for (w, h) in [(80u16, 24u16), (60, 16), (80, 20)] {
            let r = rows(&draw(&s, w, h));
            let foot = footer_lines(&s, (w - 4) as usize, Pal(false)).len() as u16;
            let reg = regions_with(Rect::new(0, 0, w, h), false, foot);
            let st = &r[h as usize - reg.footer.height as usize..].join(" ");
            assert!(st.contains("recorded"), "{w}x{h}: {r:#?}");
            assert!(!st.contains('│') && !st.contains('╰'), "{w}x{h}: {st:?}");
        }
    }

    // ---- steering ----

    /// A write call in the hosted tile after a wheel tick that came while
    /// the transcript still fit: the row is on screen and the view follows
    /// it.
    #[test]
    fn a_write_row_shows_while_running_even_after_a_stray_wheel_tick() {
        let mut i = info(false);
        i.hosted = true;
        for (w, h) in [(120u16, 30u16), (80, 24)] {
            let mut s = PaneState::new(i.clone());
            // the rows layout (`/transcript rows`); the quiet tests set it off
            s.transcript_rows = true;
            s.begin_turn("write quicksort.py");
            let _ = draw(&s, w, h);
            s.on_mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 5,
                row: 2,
                modifiers: KeyModifiers::NONE,
            });
            for k in 0..30 {
                s.apply(PaneEvent::Text(format!("plan line {k}\n")));
            }
            s.apply(PaneEvent::ToolStarted(view("c1", "write", "quicksort.py")));
            assert_eq!(s.scroll, 0, "{w}x{h}");
            let r = rows(&draw(&s, w, h));
            let (y, _) = row_with(&r, "write  quicksort.py");
            // The status row has no step words: the call is named once.
            // (The status row is the last with the count; the mascot block's
            // session line carries it at the top too.)
            let sy = r.iter().rposition(|l| l.contains(" 0 recorded")).unwrap();
            assert!(y < sy, "{w}x{h}: {r:#?}");
            assert!(!r.iter().any(|l| l.contains("perceive")), "{w}x{h}");
            assert!(
                !r.iter().any(|l| l.contains("writing quicksort.py")),
                "{w}x{h}: {r:#?}"
            );
            assert!(
                r.iter().any(|l| l.contains("plan line 29")),
                "{w}x{h}: {r:#?}"
            );
        }
    }

    #[test]
    fn hosted_the_welcome_says_what_govrun_is_and_standalone_does_not() {
        let mut i = info(false);
        i.hosted = true;
        let s = PaneState::new(i);
        let text = |w: usize, s: &PaneState| -> Vec<String> {
            bare_welcome(s, w, 20, None, Pal(false))
                .iter()
                .map(|l| l.to_string())
                .collect()
        };
        let wide = text(140, &s);
        assert!(wide.iter().any(|l| l.trim() == HOSTED_WELCOME), "{wide:#?}");
        let narrow = text(60, &s);
        assert!(
            narrow.iter().any(|l| l.trim() == HOSTED_WELCOME_SHORT),
            "{narrow:#?}"
        );
        assert!(
            !narrow.iter().any(|l| l.contains("Claude Code")),
            "{narrow:#?}"
        );
        let alone = PaneState::new(info(false));
        for w in [140, 60] {
            let t = text(w, &alone);
            assert!(!t.iter().any(|l| l.contains("beside it")), "{t:#?}");
        }
    }

    #[test]
    fn the_brand_yields_and_the_hints_keep_one_row_from_60_columns() {
        let hints = "Enter send   / commands   ? keys";
        for hosted in [false, true] {
            let mut i = info(false);
            i.hosted = hosted;
            let s = PaneState::new(i);
            let lines = |w: u16| -> Vec<String> {
                footer_lines(&s, (w - 2 * GUTTER) as usize, Pal(false))
                    .iter()
                    .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
                    .collect()
            };
            for w in [60u16, 79, 80, 100, 120] {
                let f = lines(w);
                // A tile at 60 drops whole hints from the end (the model and
                // the count are the last to go).
                let want = if hosted && w == 60 {
                    "Enter send"
                } else {
                    hints
                };
                assert!(
                    f.iter().any(|l| l.trim_end().ends_with(want)),
                    "hosted={hosted} {w}: {f:#?}"
                );
                for l in &f {
                    assert!(l.width() <= (w - 2 * GUTTER) as usize, "{w}: {f:#?}");
                }
                if hosted {
                    assert_eq!(f.len(), 1, "hosted={hosted} {w}: {f:#?}");
                }
                // The brand words come only when the row has room for them
                // after the face and the counts (never at these widths with
                // the hints beside them); the face always heads the row.
                assert!(f[0].starts_with(FACE), "hosted={hosted} {w}: {f:#?}");
                assert!(
                    !f[0].contains(STATUS_BRAND_SHORT) && !f[0].contains(STATUS_BRAND),
                    "hosted={hosted} {w}: {f:#?}"
                );
            }
            // Wide enough: the brand words before the model.
            let wide: String = footer_lines(&s, 200, Pal(false))[0]
                .spans
                .iter()
                .map(|x| x.content.as_ref())
                .collect();
            assert!(
                wide.contains(&format!("{STATUS_BRAND}claude-sonnet-5")),
                "hosted={hosted}: {wide:?}"
            );
            // On screen at 120: the model, the counts, the hints.
            let r = rows(&draw(&s, 120, 30));
            assert!(
                r[28].starts_with(&format!("  {FACE}claude-sonnet-5 · watch only")),
                "{r:#?}"
            );
        }
    }

    fn ask_info(origin: govrun_govern::AskOrigin) -> govrun_govern::AskInfo {
        govrun_govern::AskInfo {
            origin,
            key: "bash".into(),
            target: String::new(),
        }
    }

    fn row_text(h: &[(&str, &str)]) -> String {
        h.iter()
            .map(|(k, w)| format!("{k} {w}"))
            .collect::<Vec<_>>()
            .join("   ")
    }

    #[test]
    fn the_ask_row_offers_s_and_p_when_the_ask_can_be_remembered() {
        let mut s = PaneState::new(info(false));
        s.ask = Some(ask("a1"));
        s.note_ask_info(
            "a1",
            ask_info(govrun_govern::AskOrigin::Policy(1, Box::default())),
        );
        assert_eq!(
            row_text(&ask_hints(&s)),
            "y allow   n deny   s this session   p add rule   ? keys"
        );
        s.drawer = true;
        assert_eq!(
            row_text(&ask_hints(&s)),
            "y allow   n deny   s this session   p add rule   g close"
        );
    }

    #[test]
    fn a_tile_keeps_both_answers_beside_long_facts() {
        let mut s = PaneState::new(PaneInfo {
            hosted: true,
            ..info(true)
        });
        s.recorded = 1234;
        s.ask = Some(ask("a1"));
        s.note_ask_info(
            "a1",
            ask_info(govrun_govern::AskOrigin::Policy(1, Box::default())),
        );
        for width in [60, 72, 90, 110] {
            let text: String = footer_lines(&s, width, Pal(false))
                .iter()
                .flat_map(|l| l.spans.iter().map(|x| x.content.to_string()))
                .collect();
            assert!(
                text.contains("y allow") && text.contains("n deny"),
                "{width}: {text:?}"
            );
        }
    }

    #[test]
    fn the_ask_row_hides_s_and_p_for_a_floor_ask() {
        let mut s = PaneState::new(info(false));
        s.ask = Some(ask("a1"));
        s.note_ask_info("a1", ask_info(govrun_govern::AskOrigin::Floor));
        assert_eq!(row_text(&ask_hints(&s)), "y allow   n deny   ? keys");
        s.remember.clear();
        s.drawer = true;
        assert_eq!(row_text(&ask_hints(&s)), "y allow   n deny   g close");
    }

    #[test]
    fn a_repeated_ask_hints_at_s_and_p() {
        let mut s = PaneState::new(info(false));
        let policy = || ask_info(govrun_govern::AskOrigin::Policy(1, Box::default()));
        s.ask = Some(ask("a1"));
        s.note_ask_info("a1", policy());
        assert_eq!(s.hint, None, "the first ask says nothing");
        s.answered("a1", true);
        s.ask = Some(ask("a2"));
        s.note_ask_info("a2", policy());
        assert_eq!(s.hint.as_deref(), Some(crate::pane::REPEAT_ASK_HINT));
        // A floor ask never nudges, even for the same key.
        let mut f = PaneState::new(info(false));
        f.note_ask_info("a1", policy());
        f.answered("a1", true);
        f.note_ask_info("a2", ask_info(govrun_govern::AskOrigin::Floor));
        assert_eq!(f.hint, None);
    }

    #[test]
    fn the_repeat_hint_clears_when_the_ask_is_answered() {
        let mut s = PaneState::new(info(false));
        let policy = || ask_info(govrun_govern::AskOrigin::Policy(1, Box::default()));
        s.ask = Some(ask("a1"));
        s.note_ask_info("a1", policy());
        s.answered("a1", true);
        s.ask = Some(ask("a2"));
        s.note_ask_info("a2", policy());
        assert!(s.hint.is_some());
        s.answered("a2", false);
        assert_eq!(s.hint, None);
    }

    // ---- the small Guardian ----

    fn ask(id: &str) -> AskView {
        AskView {
            ask_id: id.into(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            subject: "bash · rm -rf build".into(),
            reason: None,
            decision: None,
        }
    }

    #[test]
    fn the_thinking_tail_rotates_the_gate_and_harness_lines_every_eight_seconds() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false));
        s.begin_turn_at("go", t0);
        s.recorded = 3;
        let at = |s: &mut PaneState, secs: u64| {
            s.now_override = Some(t0 + Duration::from_secs(secs));
            s.thinking_tail().0
        };
        assert_eq!(at(&mut s, 4), "thinking");
        assert_eq!(at(&mut s, 7), "thinking");
        assert_eq!(at(&mut s, 8), "GovRun gate: observe · 3 recorded");
        assert_eq!(at(&mut s, 10), "GovRun gate: observe · 3 recorded");
        let b = at(&mut s, 11);
        assert!(b.starts_with("SecureVector harness · 0 blocked · "), "{b}");
        assert!(b.ends_with(" so far"), "{b}");
        assert_eq!(at(&mut s, 14), "thinking");
        assert_eq!(at(&mut s, 22), "GovRun gate: observe · 3 recorded");
        // On screen, in the thinking line.
        s.now_override = Some(t0 + Duration::from_secs(9));
        let r = rows(&draw(&s, 120, 30));
        row_with(&r, "GovRun gate: observe · 3 recorded");
        // An ask pending: the tail shows it, no rotation.
        s.ask = Some(ask("a1"));
        assert_eq!(at(&mut s, 9), "ask · bash · rm -rf build");
        s.ask = None;
        // Streaming output ends the line; idle has none.
        s.apply_at(PaneEvent::Text("Hi".into()), t0 + Duration::from_secs(9));
        let r = rows(&draw(&s, 120, 30));
        assert!(!r.iter().any(|l| l.contains("GovRun gate")), "{r:#?}");
    }

    #[test]
    fn each_recorded_alert_plays_one_reaction_and_a_replay_plays_none() {
        let mut s = PaneState::new(info(false));
        s.begin_turn("go");
        let events = || {
            vec![
                PaneEvent::Ask(ask("a1")),
                PaneEvent::ToolStarted(view("c2", "edit", "src/x.rs")),
                PaneEvent::ToolFinished {
                    call: view("c2", "edit", "src/x.rs"),
                    summary: "blocked by policy rule 1".into(),
                    verdict: "blocked".into(),
                },
                PaneEvent::Note(govrun_agent::NoteKind::Flag, "egress to example.com".into()),
            ]
        };
        for e in events() {
            s.apply(e);
        }
        assert_eq!(s.reactions_fired, 3);
        assert_eq!(s.reaction.unwrap().state, WardenState::Flagged);
        s.answered("a1", true);
        assert_eq!(s.reactions_fired, 3, "an answer plays nothing");
        assert_ne!(s.warden().0, WardenState::Ask, "back to the derived state");
        // The same ask and block again: nothing new.
        s.apply(PaneEvent::Ask(ask("a1")));
        s.apply(PaneEvent::ToolFinished {
            call: view("c2", "edit", "src/x.rs"),
            summary: "blocked".into(),
            verdict: "blocked".into(),
        });
        assert_eq!(s.reactions_fired, 3);
        // Events recorded before the pane opened (a replay) play none.
        let mut r = PaneState::new(info(false));
        r.begin_turn("go");
        let before = r.opened - Duration::from_secs(1);
        for e in events() {
            r.apply_at(e, before);
        }
        assert_eq!(r.reactions_fired, 0);
        assert!(r.reaction.is_none());
    }

    #[test]
    fn a_reaction_plays_then_the_state_returns() {
        let mut s = PaneState::new(info(false));
        let t0 = s.opened;
        s.info.animate = true;
        s.apply_at(
            PaneEvent::Note(govrun_agent::NoteKind::Flag, "flag".into()),
            t0,
        );
        s.now_override = Some(t0 + Duration::from_millis(500));
        assert_eq!(s.warden().0, WardenState::Flagged);
        assert!(s.wants_tick(), "a playing reaction ticks while idle");
        s.now_override = Some(t0 + REACT_FLAGGED + Duration::from_millis(100));
        assert_eq!(s.warden().0, WardenState::Idle);
        assert!(!s.wants_tick());
        // An ask holds its face until it is answered.
        s.apply_at(PaneEvent::Ask(ask("a9")), t0);
        s.ask = Some(ask("a9"));
        s.now_override = Some(t0 + Duration::from_secs(30));
        assert_eq!(s.warden(), (WardenState::Ask, 0));
        // Reduced motion: the first frame, whatever the tick.
        let mut still = PaneState::new(info(false));
        still.info.animate = true;
        still.reduced_motion = true;
        still.wait_tick = 3;
        assert_eq!(still.warden(), (WardenState::Idle, 0));
    }

    #[test]
    fn a_block_holds_until_a_key_and_done_smiles_for_two_seconds() {
        let mut s = PaneState::new(info(false));
        let t0 = s.opened;
        s.info.animate = true;
        s.reduced_motion = false;
        s.begin_turn("go");
        s.apply_at(PaneEvent::ToolStarted(view("c1", "bash", "sudo ls")), t0);
        s.apply_at(
            PaneEvent::ToolFinished {
                call: view("c1", "bash", "sudo ls"),
                summary: "blocked by the floor".into(),
                verdict: "blocked".into(),
            },
            t0,
        );
        s.apply_at(
            PaneEvent::TurnDone {
                stop: "end_turn".into(),
                totals: s.totals.clone(),
            },
            t0,
        );
        // Held across ticks and past its first three seconds: the turn's
        // done face never covers it.
        for secs in [1, 3, 10, 120] {
            s.now_override = Some(t0 + Duration::from_secs(secs));
            s.wait_tick = (secs * 12) as u32;
            assert_eq!(s.warden().0, WardenState::Blocked, "{secs} s");
            assert_eq!(block_face(&s), (WardenState::Blocked, 0));
        }
        assert!(!s.wants_tick(), "a held block is still: no redraws");
        // The next key lets it go.
        let _ = s.on_key(key(KeyCode::Char('a')));
        assert_eq!(s.warden().0, WardenState::Idle);
        // Done: two seconds ([`govrun_mascot::DONE_TICKS`] at 12 Hz), then idle.
        assert_eq!(
            crate::pane::REACT_DONE,
            Duration::from_millis(u64::from(govrun_mascot::DONE_TICKS) * 1000 / 12)
        );
        let mut d = PaneState::new(info(false));
        let t0 = d.opened;
        d.info.animate = true;
        d.begin_turn("go");
        d.apply_at(
            PaneEvent::TurnDone {
                stop: "end_turn".into(),
                totals: d.totals.clone(),
            },
            t0,
        );
        d.now_override = Some(t0 + Duration::from_millis(1_900));
        assert_eq!(d.warden().0, WardenState::Done);
        assert!(crate::full::status_line_text(&d, 116).starts_with(" ^_^ "));
        d.now_override = Some(t0 + Duration::from_millis(2_100));
        assert_eq!(d.warden().0, WardenState::Idle);
        // Reduced motion: still faces, the states by glyph alone.
        let mut r = PaneState::new(info(false));
        r.info.animate = true;
        r.reduced_motion = true;
        r.begin_turn("go");
        r.wait_tick = 7;
        assert_eq!(r.warden().1, 0);
        // A flag at the turn's end keeps its two seconds: done never cuts
        // an alert short.
        let mut f = PaneState::new(info(false));
        let t0 = f.opened;
        f.begin_turn("go");
        f.apply_at(
            PaneEvent::Note(govrun_agent::NoteKind::Flag, "flag".into()),
            t0,
        );
        f.apply_at(
            PaneEvent::TurnDone {
                stop: "end_turn".into(),
                totals: f.totals.clone(),
            },
            t0,
        );
        f.now_override = Some(t0 + Duration::from_millis(500));
        assert_eq!(f.warden().0, WardenState::Flagged);
    }

    #[test]
    fn a_reaction_changes_only_the_face_cells_at_80x24_and_120x30() {
        for (w, h) in [(80u16, 24u16), (120, 30)] {
            for hosted in [false, true] {
                let mut i = info(false);
                i.hosted = hosted;
                let mut s = PaneState::new(i);
                s.begin_turn("go");
                s.apply(PaneEvent::ToolStarted(view("c2", "edit", "src/x.rs")));
                s.apply(PaneEvent::ToolFinished {
                    call: view("c2", "edit", "src/x.rs"),
                    summary: "blocked by policy rule 1".into(),
                    verdict: "blocked".into(),
                });
                s.apply(PaneEvent::TurnDone {
                    stop: "end_turn".into(),
                    totals: s.totals.clone(),
                });
                assert_eq!(s.reaction.unwrap().state, WardenState::Blocked);
                let during = rows(&draw(&s, w, h));
                let mut calm = s.clone();
                calm.reaction = None;
                let before = rows(&draw(&calm, w, h));
                assert_eq!(during.len(), before.len());
                // The mascot block's face takes the same state:
                // only its own cells change there.
                let block = mascot_block_shows(&s, Rect::new(0, 0, w, h));
                let face_rows = if block { MASCOT_MIN_ROWS as usize } else { 0 };
                let mut changed = Vec::new();
                for (y, (a, b)) in during.iter().zip(&before).enumerate() {
                    if a != b && y < face_rows {
                        let (a, b): (Vec<char>, Vec<char>) =
                            (a.chars().collect(), b.chars().collect());
                        for x in 0..a.len() {
                            if a[x] != b[x] {
                                assert!(
                                    (2..2 + WELCOME_FACE_COLS).contains(&x),
                                    "{w}x{h} block {y}"
                                );
                            }
                        }
                    } else if a != b {
                        changed.push(y);
                        // Only the five face cells after the gutter.
                        let (a, b): (Vec<char>, Vec<char>) =
                            (a.chars().collect(), b.chars().collect());
                        assert_eq!(a.len(), b.len());
                        for x in 0..a.len() {
                            if a[x] != b[x] {
                                assert!((2..7).contains(&x), "{w}x{h} row {y} col {x}");
                            }
                        }
                    }
                }
                assert_eq!(changed.len(), 1, "{w}x{h}: {during:#?}");
                assert!(during[changed[0]].contains(" x_x "), "{during:#?}");
            }
        }
    }

    #[test]
    fn no_label_in_the_harness_is_all_caps() {
        let shouted = |r: &[String]| -> Vec<String> {
            r.iter()
                .flat_map(|row| {
                    row.split(|c: char| !c.is_ascii_alphabetic())
                        .filter(|w| w.len() >= 4 && w.chars().all(|c| c.is_ascii_uppercase()))
                        .map(|w| format!("{w:?} in {row:?}"))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        for enforced in [false, true] {
            let mut s = turned(enforced);
            // The drawer's context row as the ledger writes it, and its
            // detail rows (`Context`).
            let ledger = govrun_context::Ledger::new(
                govrun_context::Budget::new(200_000),
                govrun_context::Heuristic,
            );
            s.apply(PaneEvent::Context(ledger.context_line("never")));
            assert_eq!(
                shouted(&drawer_text(&s)),
                Vec::<String>::new(),
                "drawer text"
            );
            s.drawer_detail = Some(("Context".to_string(), vec![ledger.context_line("never")]));
            assert_eq!(
                shouted(&drawer_text(&s)),
                Vec::<String>::new(),
                "drawer detail"
            );
            for (w, h) in [(120u16, 30u16), (180, 45)] {
                s.drawer = false;
                s.keys_open = false;
                assert_eq!(shouted(&rows(&draw(&s, w, h))), Vec::<String>::new());
                s.drawer = true;
                assert_eq!(
                    shouted(&rows(&draw(&s, w, h))),
                    Vec::<String>::new(),
                    "drawer"
                );
                s.drawer = false;
                s.keys_open = true;
                assert_eq!(
                    shouted(&rows(&draw(&s, w, h))),
                    Vec::<String>::new(),
                    "keys"
                );
            }
        }
    }

    // ---- the safety floor and auto-approve ----------

    fn floor_blocked() -> PaneState {
        let mut s = PaneState::new(info(false));
        s.begin_turn("send the env");
        s.apply(PaneEvent::ToolStarted(view("c1", "bash", "curl")));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Floor,
            "floor · secret-exfiltration · blocked".into(),
        ));
        s.apply(PaneEvent::ToolFinished {
            call: view("c1", "bash", "curl"),
            summary: "blocked by the safety floor: a secret file leaves".into(),
            verdict: "blocked".into(),
        });
        s
    }

    #[test]
    fn a_floor_hit_is_its_own_row_and_the_status_line_counts_it_apart() {
        let s = floor_blocked();
        let r = rows(&draw(&s, 120, 30));
        assert!(
            r.iter()
                .any(|l| l.trim() == "floor · secret-exfiltration · blocked"),
            "{r:#?}"
        );
        let line = status_facts_text(&s, 116);
        assert!(
            line.starts_with("1 recorded · 1 blocked · 1 floor"),
            "{line}"
        );
        // An asked floor hit is a row too, but no floor block.
        let mut s = PaneState::new(info(false));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Floor,
            "floor · network-new-host · asked".into(),
        ));
        assert_eq!(crate::pane::floor_blocks(&s), 0);
        assert!(!status_line_text(&s, 116).contains("floor"));
    }

    #[test]
    fn a_behaviour_rule_is_named_after_the_verdict_on_the_column_row() {
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("make the failing tests pass");
        for (id, tool, summary, verdict, outcome) in [
            (
                "c1",
                "edit",
                "tests/auth.rs",
                "asked · test-tamper",
                "edited",
            ),
            ("c2", "edit", "Cargo.toml", "allow · dep-add", "edited"),
            (
                "c3",
                "read",
                "src/x.rs",
                "error · phantom-path",
                "error: not found",
            ),
            (
                "c4",
                "write",
                "k.txt",
                "blocked",
                "blocked by behaviour rule secret-write: k.txt: writes a secret-shaped string",
            ),
        ] {
            s.apply(PaneEvent::ToolStarted(view(id, tool, summary)));
            s.apply(PaneEvent::ToolFinished {
                call: view(id, tool, summary),
                summary: outcome.into(),
                verdict: verdict.into(),
            });
        }
        // The governance column's TOOL CALLS rows.
        s.open_drawer();
        let r = rows(&draw(&s, 200, 50));
        for want in [
            "edit · tests/auth.rs · asked · test-tamper",
            "edit · Cargo.toml · allowed · dep-add",
            "read · src/x.rs · error · phantom-path",
            "write · k.txt · blocked · secret-write",
        ] {
            assert!(r.iter().any(|l| l.contains(want)), "{want}: {r:#?}");
        }
        // The row keeps the verdict word alone: an error still counts as one.
        let errors = s
            .items
            .iter()
            .filter(|i| matches!(i, crate::pane::Item::Tool(t) if t.verdict.as_deref() == Some("error")))
            .count();
        assert_eq!(errors, 1);
    }

    #[test]
    fn a_floor_row_is_danger_when_blocked_and_warning_when_asked() {
        let mut i = info(false);
        i.color = true;
        for (text, tone) in [
            ("floor · secret-exfiltration · blocked", DANGER),
            ("floor · privilege · asked", WARNING),
        ] {
            let mut s = PaneState::new(i.clone());
            s.begin_turn("x");
            s.apply(PaneEvent::Note(govrun_agent::NoteKind::Floor, text.into()));
            let b = draw(&s, 120, 30);
            let r = rows(&b);
            let (y, _) = row_with(&r, text);
            let x = r[y].chars().position(|c| c == 'f').unwrap() as u16;
            assert_eq!(
                b[(x, y as u16)].fg,
                Pal(true).fg(tone).fg.unwrap(),
                "{text}"
            );
        }
    }

    #[test]
    fn auto_approve_shows_on_the_status_line_only_when_on() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(true);
        assert!(!status_line_text(&s, 116).contains(AUTO_APPROVE_WORD));
        s.auto_approve = true;
        assert!(
            status_line_text(&s, 116).contains(AUTO_APPROVE_WORD),
            "{}",
            status_line_text(&s, 116)
        );
        // The top says no mode: auto-approve is on the row under the input.
        let (left, _) = header_spans(&s, 140, Pal(false));
        let head: String = left.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(head, "◆ GovRun 0.1.0 · harness by SecureVector");
        let spans = status_spans(&s, 116, Pal(true));
        let word = spans
            .iter()
            .find(|x| x.content == AUTO_APPROVE_WORD)
            .unwrap();
        // A mode, not a state: grey.
        assert_eq!(word.style.fg, Pal(true).fg(SECONDARY).fg);
    }

    #[test]
    fn an_auto_approved_row_reads_allowed_auto() {
        assert_eq!(
            crate::pane::verdict_word("allow (auto)", true),
            "allowed · auto"
        );
    }

    #[test]
    fn hosted_the_welcome_mentions_auto_approve_only_when_on() {
        let mut i = info(false);
        i.hosted = true;
        let text = |s: &PaneState| -> Vec<String> {
            bare_welcome(s, 140, 20, None, Pal(false))
                .iter()
                .map(|l| l.to_string())
                .collect()
        };
        let mut s = PaneState::new(i);
        assert!(!text(&s).iter().any(|l| l.contains("auto-approve")));
        s.auto_approve = true;
        // The session's first line says it; the welcome adds no second.
        assert!(
            !text(&s).iter().any(|l| l.contains("auto-approve on")),
            "{:#?}",
            text(&s)
        );
    }

    fn saving_and_budget() -> (
        govrun_core::savings::SavingsLedger,
        govrun_core::budget::SpendBudget,
    ) {
        let mut savings = govrun_core::savings::SavingsLedger::default();
        savings.set_input_price(2.0);
        savings.add(
            govrun_core::savings::SavingSource::Cache,
            100_000,
            Some(120_000),
        );
        let mut budget = govrun_core::budget::SpendBudget::default();
        budget.set_session(2_000_000).unwrap();
        (savings, budget)
    }

    #[test]
    fn the_footer_reads_the_spend_against_the_budget_and_the_saving_and_folds_both() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        let (savings, budget) = saving_and_budget();
        s.apply(PaneEvent::Totals(crate::observer::Totals {
            model: "claude-sonnet-5".into(),
            cost_micro_usd: 420_000,
            budget_spent: 420_000,
            savings: Box::new(savings),
            budget,
            ..Default::default()
        }));
        // 120 columns: the facts keep the whole row, the hints go under.
        let r = rows(&draw(&s, 120, 40));
        let row = last_with(&r, "0 recorded");
        assert!(
            row.starts_with(&format!(
                "  {FACE}claude-sonnet-5 · watch only · 0 recorded · context – · $0.42 of $2.00 · saved ≈ $0.12"
            )),
            "{row:?}"
        );
        // 80 columns: the facts wrap onto their own row, the spend and the
        // saving kept.
        let r = rows(&draw(&s, 80, 24));
        let row = last_with(&r, "0 recorded");
        assert!(row.contains("$0.42") && row.contains("saved"), "{row:?}");
        assert!(row.contains("context –"), "{row:?}");
        // No budget: the plain spend, the saving still beside it.
        s.totals.budget = Default::default();
        let r = rows(&draw(&s, 120, 40));
        let row = last_with(&r, "0 recorded");
        assert!(row.contains("context – · $0.42 · saved ≈ $0.12"), "{row:?}");
        // Under half a cent saved: no saving on the row.
        *s.totals.savings = Default::default();
        let r = rows(&draw(&s, 120, 40));
        let row = last_with(&r, "0 recorded");
        assert!(!row.contains("saved"), "{row:?}");
    }

    #[test]
    fn the_drawers_context_section_says_what_was_saved() {
        let mut s = turned(false);
        *s.totals.savings = saving_and_budget().0;
        s.toggle_sec(Sec::Context);
        let t = drawer_text(&s);
        assert!(t.iter().any(|l| l.trim() == "saved ≈ $0.12"), "{t:#?}");
    }

    #[test]
    fn a_reached_budget_holds_the_row_under_the_input() {
        let mut s = PaneState::new(info(false));
        let (_, budget) = saving_and_budget();
        s.apply(PaneEvent::Totals(crate::observer::Totals {
            model: "claude-sonnet-5".into(),
            cost_micro_usd: 2_000_000,
            budget_spent: 2_000_000,
            budget,
            ..Default::default()
        }));
        let line = "budget reached · $2.00 this session · /budget <usd> raises it for this session · /budget off";
        assert_eq!(s.budget_reached_line().as_deref(), Some(line));
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, line);
    }

    // ---- the design pass ------------------------------------

    fn ask_view(id: &str) -> AskView {
        AskView {
            ask_id: id.into(),
            tool: "bash".into(),
            summary: "bash · rm".into(),
            subject: "rm -rf target".into(),
            reason: Some("policy rule 1: shell".into()),
            decision: None,
        }
    }

    /// A tool row with `took` and `subject` on the transcript grid.
    fn grid_row(subject: &str, took_ms: u64, verdict: &str) -> crate::pane::ToolRow {
        crate::pane::ToolRow {
            call_id: "c1".into(),
            tool: "read".into(),
            summary: format!("read {subject}"),
            verdict: Some(verdict.into()),
            outcome: if verdict == "blocked" {
                "blocked by user: no".into()
            } else {
                String::new()
            },
            expanded: false,
            bytes: 0,
            subject: subject.into(),
            asked: false,
            scored: false,
            waiting: false,
            started: None,
            took: Some(Duration::from_millis(took_ms)),
            change: None,
            image: false,
        }
    }

    fn plain(l: &Line<'_>) -> String {
        l.spans.iter().map(|x| x.content.as_ref()).collect()
    }

    #[test]
    fn the_palette_shows_the_first_screen_and_a_typed_letter_collapses_it() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let p = Pal(true);
        let l = crate::choices::palette("");
        let (lines, owner) = palette_with_first_screen(&l, 118, 46, p);
        let text: Vec<String> = lines.iter().map(plain).collect();
        assert!(text[0].starts_with(govrun_tui::brand::PRODUCT), "{text:#?}");
        assert!(text.iter().any(|t| t.contains("/launcher")));
        assert!(text.iter().any(|t| t.starts_with("Start")), "{text:#?}");
        assert_eq!(lines.len(), owner.len());
        assert!(owner[..10].iter().all(Option::is_none));
        let l = crate::choices::palette("cmp");
        let (lines, _) = palette_with_first_screen(&l, 78, 22, p);
        let text: Vec<String> = lines.iter().map(plain).collect();
        assert!(text.iter().all(|t| !t.contains("/budget")), "{text:#?}");
        assert!(text.iter().any(|t| t.ends_with(" ★")));
        assert!(text.iter().any(|t| t.contains("/compact")), "{text:#?}");
        // At 24 rows the unfiltered palette keeps rows beside the screen.
        let l = crate::choices::palette("");
        let (lines, _) = palette_with_first_screen(&l, 78, 20, p);
        assert!(lines.len() <= 20);
        assert!(!lines.iter().map(plain).any(|t| t.contains("/launcher")));
        assert!(lines.iter().map(plain).any(|t| t.starts_with("Start")));
    }

    #[test]
    fn a_tool_row_sits_on_the_grid_at_80_and_120_columns() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let long = format!("{}main.rs", "src/a/deeply/nested/module/".repeat(6));
        let long = long.as_str();
        for cols in [80usize, 120] {
            // The transcript's width inside the gutters, less the row's
            // own two-column indent.
            let w = cols - 4 - 2;
            let row = plain(&crate::pane::tool_line(
                &grid_row(long, 1_234, "allow"),
                true,
                false,
                w,
                Pal(false),
            ));
            assert_eq!(row.width(), w, "{cols}: {row:?}");
            assert!(row.starts_with("● read · …"), "{cols}: {row:?}");
            assert!(row.contains("main.rs · allowed"), "{cols}: {row:?}");
            assert!(
                row.ends_with("  1.2 s"),
                "{cols}: the time right-aligned: {row:?}"
            );
            // A short target is whole; the time still at the edge.
            let short = plain(&crate::pane::tool_line(
                &grid_row("a.rs", 300, "allow"),
                true,
                false,
                w,
                Pal(false),
            ));
            assert!(short.starts_with("● read · a.rs · allowed  "), "{short:?}");
            assert!(short.ends_with("0.3 s") && short.width() == w, "{short:?}");
            // Under a tenth of a second there is no time to tell.
            let quick = plain(&crate::pane::tool_line(
                &grid_row("a.rs", 40, "allow"),
                true,
                false,
                w,
                Pal(false),
            ));
            assert_eq!(quick.trim_end(), "● read · a.rs · allowed");
        }
        // The glyphs: blocked `✗`, waiting `◦`, selected `▸`.
        let blocked = plain(&crate::pane::tool_line(
            &grid_row("a.rs", 40, "blocked"),
            true,
            false,
            74,
            Pal(false),
        ));
        assert!(
            blocked.starts_with("✗ read · a.rs · blocked · you"),
            "{blocked:?}"
        );
        let mut waiting = grid_row("a.rs", 0, "allow");
        waiting.verdict = None;
        waiting.took = None;
        waiting.waiting = true;
        let w = plain(&crate::pane::tool_line(
            &waiting,
            true,
            false,
            74,
            Pal(false),
        ));
        assert!(w.starts_with("◦ read · a.rs · waiting for you"), "{w:?}");
        let sel = plain(&crate::pane::tool_line(
            &grid_row("a.rs", 40, "allow"),
            true,
            true,
            74,
            Pal(false),
        ));
        assert!(sel.starts_with("▸ read · a.rs"), "{sel:?}");
        // On screen: the glyph at column 4 at both widths, the time's last
        // cell at the transcript's right edge.
        for cols in [80u16, 120] {
            let s = turned(true);
            let r = rows(&draw(&s, cols, 30));
            let (_, ls) = row_with(&r, "bash  ls");
            assert_eq!(col_of(ls, "●"), 4, "{ls:?}");
            let (_, edit) = row_with(&r, "edit  src/x.rs");
            assert_eq!(col_of(edit, "✕"), 4, "{edit:?}");
        }
    }

    #[test]
    fn one_blank_line_between_turns_and_none_inside_one() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(true);
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: crate::observer::Totals::default(),
        });
        s.begin_turn("and again");
        s.apply(PaneEvent::Text("Second answer.".into()));
        let lines: Vec<String> = s.transcript(100).iter().map(plain).collect();
        let users: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.starts_with("› "))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(users.len(), 2, "{lines:#?}");
        // The second turn opens after exactly one blank line.
        assert!(lines[users[1] - 1].is_empty(), "{lines:#?}");
        assert!(!lines[users[1] - 2].is_empty(), "{lines:#?}");
        // Inside a turn, one blank line under the question and no other.
        for (i, l) in lines.iter().enumerate() {
            if l.is_empty() {
                assert!(
                    users.contains(&(i + 1)) || users.contains(&(i - 1)),
                    "a blank inside a turn at {i}: {lines:#?}"
                );
            }
        }
        // Indents: the user line at the transcript's edge (column 2 on
        // screen), prose and tool rows two in (column 4).
        assert!(
            lines.iter().any(|l| l == "  Listing the files now."),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("  ● bash  ls")),
            "{lines:#?}"
        );
    }

    #[test]
    fn the_header_row_has_no_model_or_mode() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = turned(true);
        s.ask = None;
        let (l, r) = header_spans(&s, 116, Pal(true));
        let left: String = l.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(left, "◆ GovRun 0.1.0 · harness by SecureVector");
        assert!(r.is_empty(), "nothing on the right with no ask");
        // The diamond is the brand mark; the name and mode keep their own tones.
        assert_eq!(l[0].style.fg, Some(crate::pane::ACCENT));
        assert!(
            l.iter()
                .skip(1)
                .all(|x| x.style.fg != Some(crate::pane::ACCENT) || x.content == "SecureVector")
        );
        // With asks waiting: `N waiting` on the right, in the ask colour.
        s.apply(PaneEvent::Ask(ask_view("a1")));
        let (_, r) = header_spans(&s, 116, Pal(true));
        let right: String = r.iter().map(|x| x.content.as_ref()).collect();
        assert_eq!(right, "1 waiting");
        assert_eq!(r[0].style.fg, Some(crate::pane::WARNING));
        assert!(r[0].style.bg.is_none(), "no filled pill");
        // Narrower or wider, the same: no model and no mode word.
        for w in [92usize, 140] {
            let (l, _) = header_spans(&s, w, Pal(false));
            let left: String = l.iter().map(|x| x.content.as_ref()).collect();
            assert_eq!(left, "◆ GovRun 0.1.0 · harness by SecureVector");
        }
        // On screen, right-aligned at the gutter.
        let r = rows(&draw(&s, 120, 30));
        assert!(r[0].trim_end().ends_with("1 waiting"), "{:?}", r[0]);
        assert_eq!(r[0].trim_end().width(), 120 - 2, "{:?}", r[0]);
    }

    #[test]
    fn compact_header_face_keeps_waiting_at_narrow_widths() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        for cols in [25usize, 30, 40, 80, 120] {
            let width = cols - 2 * GUTTER as usize;
            let (left, right) = header_spans(&s, width, Pal(false));
            let plain: String = left.iter().map(|span| span.content.as_ref()).collect();
            assert!(plain.starts_with("◆ GovRun"), "{cols}: {plain}");
            assert!(!plain.contains("watch only"), "{cols}: {plain}");
            assert!(
                width_of(&left) + width_of(&right) <= width,
                "{cols}: {plain}"
            );
        }
        s.apply(PaneEvent::Ask(ask_view("a1")));
        for cols in [27usize, 30, 40, 80, 120] {
            let width = cols - 2 * GUTTER as usize;
            let (left, right) = header_spans(&s, width, Pal(false));
            let plain: String = left.iter().map(|span| span.content.as_ref()).collect();
            let waiting: String = right.iter().map(|span| span.content.as_ref()).collect();
            assert!(plain.starts_with("◆ GovRun"), "{cols}: {plain}");
            assert_eq!(waiting, "1 waiting", "{cols}");
            assert!(
                width_of(&left) + 2 + width_of(&right) <= width,
                "{cols}: {plain} {waiting}"
            );
        }
        s.info.mascot = false;
        let (left, _) = header_spans(&s, 116, Pal(false));
        assert_eq!(left[0].content, "◆ ");
    }

    #[test]
    fn the_welcome_face_frame_follows_the_tick_and_the_header_is_the_diamond() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.info.animate = true;
        // No startup sweep: only the blink, once every six seconds.
        let blink = govrun_mascot::BLINK_EVERY - 1;
        assert!((0..blink).all(|t| header_face_frame(t) == 0));
        assert_eq!(header_face_frame(blink), 1);
        assert_eq!(header_face_frame(blink + 1), 0);
        assert_eq!(idle_face(0), REST);
        assert_eq!(idle_face(1), (WardenState::Idle, blink));
        let (left, _) = header_spans(&s, 116, Pal(true));
        assert_eq!(left[0].content, "◆ ");
        let ascii = govrun_tui::waiting::ascii_terminal();
        let head: [&str; 4] = if ascii {
            [
                "  o\\     /o  ",
                "   .-----.   ",
                "  | o _ o |  ",
                "   '-----'   ",
            ]
        } else {
            [
                "  •╲     ╱•  ",
                "   ▄█████▄   ",
                "  █ ◉ _ ◉ █  ",
                "   ▀█████▀   ",
            ]
        };
        for (i, row) in head.iter().enumerate() {
            assert_eq!(
                &compact_welcome_face_row(i, REST, Pal(true)).to_string(),
                row
            );
        }
        assert_eq!(
            compact_welcome_face_row(2, REST, Pal(false)).to_string(),
            "  | o _ o |  "
        );
        // The eye row draws the Warden's face for every state; the
        // antennae and the shell never move.
        let states = [
            WardenState::Idle,
            WardenState::Waiting,
            WardenState::Tool,
            WardenState::Ask,
            WardenState::Blocked,
            WardenState::Flagged,
            WardenState::Done,
        ];
        for st in states {
            for tick in [0, 6, 12, blink] {
                for p in [Pal(true), Pal(false)] {
                    for row in 0..MASCOT_MIN_ROWS as usize {
                        assert_eq!(compact_welcome_face_row(row, (st, tick), p).width(), 13);
                        if row != 2 {
                            assert_eq!(
                                compact_welcome_face_row(row, (st, tick), p),
                                compact_welcome_face_row(row, REST, p)
                            );
                        }
                    }
                }
                let [l, m, r] = govrun_mascot::face(st, tick, false);
                let eyes = compact_welcome_face_row(2, (st, tick), Pal(true)).to_string();
                if !ascii {
                    assert_eq!(eyes, format!("  █ {l} {m} {r} █  "));
                }
            }
        }
        // The visor carries the state's colour; the shell stays grey.
        let visor = |st| {
            compact_welcome_face_row(2, (st, 0), Pal(true)).spans[2]
                .style
                .bg
        };
        let shell = |st| {
            compact_welcome_face_row(2, (st, 0), Pal(true)).spans[1]
                .style
                .fg
        };
        assert_eq!(visor(WardenState::Idle), visor(WardenState::Waiting));
        for st in [
            WardenState::Tool,
            WardenState::Ask,
            WardenState::Blocked,
            WardenState::Done,
        ] {
            assert_ne!(visor(st), visor(WardenState::Idle), "{st:?}");
            assert_eq!(shell(st), shell(WardenState::Idle));
        }
        assert_eq!(
            visor(WardenState::Tool),
            Some(govrun_tui::theme::rgb_colour(
                govrun_tui::theme::VISOR_WORK_ROLE.dark
            ))
        );
        assert_eq!(
            shell(WardenState::Idle),
            Some(govrun_tui::theme::rgb_colour(
                govrun_tui::theme::SECONDARY_ROLE.dark
            ))
        );
        s.header_face_frame = 1;
        s.info.animate = false;
        let still = bare_welcome(&s, 80, 7, Some(govrun_mascot::Scale::Compact), Pal(false));
        assert!(still[4].to_string().contains("   '-----'   "), "{still:#?}");
        assert!(still[3].to_string().contains("| o _ o |"), "{still:#?}");
    }

    #[test]
    fn the_welcome_keeps_a_compact_face_from_48_inner_columns_and_four_text_lines_at_most() {
        let s = PaneState::new(info(false));
        for (cols, bot) in [(51u16, false), (52, true), (80, true), (120, true)] {
            // Under the mascot block's rows, where the welcome
            // is drawn in the transcript as before.
            let r = rows(&draw(&s, cols, MASCOT_BLOCK_MIN_ROWS - 1));
            let title = r
                .iter()
                .enumerate()
                .find(|(y, l)| *y >= 2 && l.contains("GovRun"))
                .map(|(y, _)| y)
                .unwrap_or_else(|| panic!("{cols}: {r:#?}"));
            // The bot draws block glyphs left of the text.
            let has_bot = r.iter().any(|l| l.contains(".-----."));
            assert_eq!(has_bot, bot, "{cols}: {r:#?}");
            let wm = col_of(&r[title], "GovRun");
            if !bot {
                assert_eq!(wm, 2, "text at the gutter");
            } else {
                assert_eq!(wm, 17, "compact face and two-column gap");
            }
            // Under the title (in its column): the claim, one blank, then
            // at most four lines, the footer's `? keys` not repeated.
            let col = |l: &String| l.chars().skip(wm).collect::<String>();
            let blank = (title + 1..)
                .find(|y| col(&r[*y]).trim().is_empty())
                .expect("a blank row");
            let under: Vec<String> = r[blank + 1..]
                .iter()
                .map(col)
                .take_while(|l| !l.trim().is_empty())
                .collect();
            assert!(!under.is_empty() && under.len() <= 4, "{cols}: {under:#?}");
            assert!(under.iter().all(|l| !l.contains("? keys")), "{under:#?}");
            assert!(
                under[0].contains("type a task and press Enter"),
                "{under:#?}"
            );
        }
    }

    #[test]
    fn drawer_rows_carry_their_time_and_drop_it_under_30_columns() {
        let mut s = turned(true);
        s.stamp_override = Some("14:02".into());
        s.call_stamps.insert("c1".into(), "14:02".into());
        s.call_stamps.insert("c2".into(), "14:03".into());
        s.apply(PaneEvent::Ask(ask_view("a1")));
        s.ask_stamps.insert("a1".into(), "14:05".into());
        if !s.gov_open.contains(&Sec::Inbox) {
            s.gov_open.push(Sec::Inbox);
        }
        let text = |w: usize| -> Vec<String> {
            drawer_lines(&s, w, 40, Pal(false))
                .0
                .iter()
                .map(plain)
                .collect()
        };
        let wide = text(40);
        let (_, ls) = row_with(&wide, "bash · ls");
        assert!(ls.ends_with("14:02") && ls.width() == 40, "{ls:?}");
        let (_, edit) = row_with(&wide, "edit · src/x.rs");
        assert!(edit.ends_with("14:03"), "{edit:?}");
        let (_, ask) = row_with(&wide, "rm -rf target");
        assert!(ask.ends_with("14:05"), "{ask:?}");
        // Under 30 columns the time is the first thing to go.
        let narrow = text(28);
        assert!(narrow.iter().all(|l| !l.contains("14:0")), "{narrow:#?}");
        assert!(narrow.iter().any(|l| l.contains("bash")), "{narrow:#?}");
    }

    /// A session with four Playwright calls and one built-in call, each
    /// allowed at 11:09, the Tool Calls section open.
    fn browser_calls() -> PaneState {
        let mut s = PaneState::new(info(true));
        s.begin_turn("play chess");
        for (id, tool) in [
            ("b0", "bash"),
            ("p1", "mcp__playwright__browser_snapshot"),
            ("p2", "mcp__playwright__browser_click"),
            ("p3", "mcp__playwright__browser_take_screenshot"),
            ("p4", "mcp__playwright__browser_wait_for"),
        ] {
            let summary = if tool == "bash" { "ls" } else { "" };
            s.apply(PaneEvent::ToolStarted(view(id, tool, summary)));
            s.apply(PaneEvent::ToolFinished {
                call: view(id, tool, summary),
                summary: "ok".into(),
                verdict: "allow".into(),
            });
            s.call_stamps.insert(id.to_string(), "11:09".to_string());
        }
        if !s.sec_open(Sec::Tools) {
            s.toggle_sec(Sec::Tools);
        }
        s
    }

    fn drawer_calls(s: &PaneState, width: usize) -> Vec<String> {
        let (lines, _) = drawer_lines(s, width, 60, Pal(false));
        let rows: Vec<String> = lines
            .iter()
            .map(plain)
            .filter(|l| l.contains(" mcp ") || l.contains("● bash"))
            .collect();
        for l in &rows {
            assert!(l.width() <= width, "{width}: {l:?}");
        }
        rows
    }

    #[test]
    fn a_goal_done_row_reads_claimed() {
        // The evidence is long prose; it is on the transcript and in the
        // `goal met?` ask, never cut into the governance row.
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.begin_turn("play");
        let v = view(
            "g1",
            "goal_done",
            "checkmate after 31 moves in the browser: moves listed, final board read back",
        );
        s.apply(PaneEvent::ToolStarted(v.clone()));
        s.apply(PaneEvent::ToolFinished {
            call: v,
            summary: "ok".into(),
            verdict: "allow".into(),
        });
        if !s.sec_open(Sec::Tools) {
            s.toggle_sec(Sec::Tools);
        }
        for width in [38, 60, 100] {
            let (lines, _) = drawer_lines(&s, width, 60, Pal(false));
            let rows: Vec<String> = lines
                .iter()
                .map(plain)
                .filter(|l| l.contains("goal_done"))
                .collect();
            assert!(
                rows.iter()
                    .any(|l| l.starts_with("  ● goal_done · claimed · ")),
                "{width}: {rows:#?}"
            );
            assert!(!rows.iter().any(|l| l.contains("moves")), "{rows:#?}");
        }
    }

    #[test]
    fn browser_calls_after_a_local_page_count_on_its_row() {
        // One navigate names the page; the browser's later calls act on
        // it and count on its row.
        let mut s = quiet_turn();
        s.toggle_sec(Sec::Egress);
        let mut nav = view(
            "n0",
            "mcp__playwright__browser_navigate",
            "playwright.browser_navigate",
        );
        nav.subject = "http://127.0.0.1:8766/".into();
        s.apply(PaneEvent::ToolStarted(nav.clone()));
        s.apply(PaneEvent::ToolFinished {
            call: nav,
            summary: "ok".into(),
            verdict: "allow".into(),
        });
        for i in 0..11 {
            let tool = if i % 2 == 0 {
                "mcp__playwright__browser_click"
            } else {
                "mcp__playwright__browser_snapshot"
            };
            let v = view(&format!("c{i}"), tool, "playwright.x");
            s.apply(PaneEvent::ToolStarted(v.clone()));
            s.apply(PaneEvent::ToolFinished {
                call: v,
                summary: "ok".into(),
                verdict: "allow".into(),
            });
        }
        // Another server's call and a blocked one do not count.
        for (id, tool, verdict) in [
            ("o1", "mcp__github__list_issues", "allow"),
            ("b1", "mcp__playwright__browser_click", "blocked"),
        ] {
            let v = view(id, tool, "x");
            s.apply(PaneEvent::ToolStarted(v.clone()));
            s.apply(PaneEvent::ToolFinished {
                call: v,
                summary: "ok".into(),
                verdict: verdict.into(),
            });
        }
        let t = drawer_text(&s);
        assert!(
            t.iter().any(|l| l == "  127.0.0.1:8766 · local · 12 calls"),
            "{t:#?}"
        );
    }

    #[test]
    fn mcp_rows_in_a_narrow_drawer_keep_what_tells_them_apart() {
        govrun_tui::glyphs::force(Some(false));
        let s = browser_calls();
        let at38 = drawer_calls(&s, 38);
        let want = [
            "  ● bash · ls · allowed",
            "  ● mcp · snapshot · ok",
            "  ● mcp · click · ok",
            "  ● mcp · take_screenshot · ok",
            "  ● mcp · wait_for · ok",
        ];
        assert_eq!(at38.len(), want.len(), "{at38:#?}");
        for (row, w) in at38.iter().zip(want) {
            assert!(row.starts_with(&format!("{w}  ")), "{row:?} != {w:?}");
            assert!(row.ends_with("11:09"), "{row:?}");
        }
        // At 30 the names are cut at their end, last; every row differs.
        let at30 = drawer_calls(&s, 30);
        assert_eq!(at30.len(), 5, "{at30:#?}");
        assert!(at30[0].starts_with("  ● bash · ls · allowed"), "{at30:#?}");
        let heads: Vec<String> = at30[1..]
            .iter()
            .map(|l| {
                l.split("  11:09")
                    .next()
                    .unwrap_or("")
                    .trim_end()
                    .to_string()
            })
            .collect();
        for h in &heads {
            assert!(
                h.starts_with("  ● mcp · ") && h.ends_with(" · ok"),
                "{heads:#?}"
            );
        }
        assert!(heads[1].contains("click"), "{heads:#?}");
        let mut uniq = heads.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), 4, "{heads:#?}");
        // Wide enough, the server comes back and the word is whole.
        let at60 = drawer_calls(&s, 60);
        assert!(
            at60.iter()
                .any(|l| l.contains("· browser_take_screenshot · allowed")),
            "{at60:#?}"
        );
        let at100 = drawer_calls(&s, 100);
        assert!(
            at100
                .iter()
                .any(|l| l.contains("● mcp playwright · browser_take_screenshot · allowed")),
            "{at100:#?}"
        );
        assert!(
            at100.iter().any(|l| l.contains("● bash · ls · allowed")),
            "{at100:#?}"
        );
    }

    #[test]
    fn a_long_tool_name_gives_way_before_the_state_word() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let long = "mcp__github-enterprise-server__create_pull_request_review_comment";
        let mut r = grid_row("src/main.rs", 0, "blocked");
        r.tool = long.into();
        r.took = None;
        let mut not_run = r.clone();
        not_run.verdict = Some("not run".into());
        let mut running = r.clone();
        running.verdict = None;
        let server = "github-enterprise-server";
        let tool = "create_pull_request_review_comment";
        for w in [40usize, 60, 76, 116, 160] {
            for (row, word) in [
                (&r, "blocked"),
                (&not_run, "not run"),
                (&running, "running"),
            ] {
                let t = plain(&crate::pane::tool_line(row, true, false, w, Pal(false)));
                assert!(t.width() <= w, "{w}: {t:?}");
                assert!(t.contains(&format!(" · {word}")), "{w}: {t:?}");
                // An external call reads `mcp <server> · <tool>`; its
                // server gives way before its tool.
                assert!(t.contains(" mcp ") && !t.contains("mcp__"), "{w}: {t:?}");
                // Whole whenever the row holds `mcp … · <tool>`.
                if w >= crate::pane::label_least(long).unwrap() {
                    assert!(t.contains(tool), "{w}: {t:?}");
                }
            }
        }
        // The server clipped on a narrow row, the tool whole; whole where
        // it fits.
        let t = plain(&crate::pane::tool_line(&r, true, false, 60, Pal(false)));
        assert!(t.starts_with("✗ mcp ") && t.contains('…'), "{t:?}");
        let t = plain(&crate::pane::tool_line(&r, true, false, 76, Pal(false)));
        assert!(t.contains(&format!("… · {tool} · ")), "{t:?}");
        let wide = plain(&crate::pane::tool_line(&r, true, false, 160, Pal(false)));
        assert!(
            wide.contains(&format!("✗ mcp {server} · {tool} · ")),
            "{wide:?}"
        );
        // No target: no empty separator.
        let mut bare = r.clone();
        bare.subject = String::new();
        bare.summary = String::new();
        let t = plain(&crate::pane::tool_line(&bare, true, false, 60, Pal(false)));
        assert!(!t.contains("·  ·") && !t.contains("· ·"), "{t:?}");
    }

    #[test]
    fn a_settled_time_reads_as_the_column_says_it() {
        for (ms, text) in [(1_234u64, "1.2 s"), (12_400, "12 s"), (90_000, "1.5 min")] {
            let row = plain(&crate::pane::tool_line(
                &grid_row("a.rs", ms, "allow"),
                true,
                false,
                74,
                Pal(false),
            ));
            assert!(row.ends_with(&format!("  {text}")), "{row:?}");
        }
    }

    // The quiet transcript (the default) and `/transcript rows`.

    fn finish(s: &mut PaneState, id: &str, tool: &str, what: &str, verdict: &str) {
        s.apply(PaneEvent::ToolStarted(view(id, tool, what)));
        s.apply(PaneEvent::ToolFinished {
            call: view(id, tool, what),
            summary: if verdict == "error" {
                "error: NotFound".into()
            } else {
                "ok".into()
            },
            verdict: verdict.into(),
        });
    }

    fn quiet_drawer(s: &PaneState, w: usize) -> Vec<String> {
        let (lines, _) = drawer_lines(s, w, 60, Pal(false));
        lines
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect()
    }

    /// A quiet turn: text, twelve calls (one an error), text.
    fn quiet_calls() -> PaneState {
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("look around");
        s.apply(PaneEvent::Text("Reading the files.".into()));
        for i in 0..11 {
            finish(
                &mut s,
                &format!("c{i}"),
                "read",
                &format!("src/{i}.rs"),
                "allow",
            );
        }
        finish(&mut s, "c11", "read", ".govrun/spill/x.txt", "error");
        s.apply(PaneEvent::Text("\n\nDone.".into()));
        s.apply(PaneEvent::Text(String::new()));
        s
    }

    fn with_checks(ok: &[bool]) -> PaneState {
        use govrun_agent::observer::SensorView;
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("add a script");
        finish(&mut s, "c1", "edit", "main.py", "allow");
        for (i, &ok) in ok.iter().enumerate() {
            s.apply(PaneEvent::SensorFinished(SensorView {
                command: format!("check-{i}"),
                ok,
                elapsed_ms: 0,
                first_line: "boom".into(),
                skipped: false,
            }));
        }
        s
    }

    #[test]
    fn passing_checks_fold_into_the_step_line_in_quiet_mode() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = with_checks(&[true, true]);
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        assert!(!r.iter().any(|l| l.contains("✓ check-")), "{r:#?}");
        // The column keeps them under the call they followed.
        if !s.sec_open(Sec::Tools) {
            s.toggle_sec(Sec::Tools);
        }
        s.drawer = true;
        let d = quiet_drawer(&s, 90);
        assert!(d.iter().any(|l| l.contains("✓ check-0")), "{d:#?}");
        // /transcript rows shows everything as before.
        s.transcript_rows = true;
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "✓ check-0 · 0.0 s");
        row_with(&r, "✓ check-1 · 0.0 s");
    }

    #[test]
    fn a_failing_check_stays_in_the_transcript() {
        govrun_tui::glyphs::force(Some(false));
        let s = with_checks(&[true, false]);
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "✗ check-1 · boom");
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        assert!(!r.iter().any(|l| l.contains("✓ check-0")), "{r:#?}");
    }

    #[test]
    fn the_quiet_transcript_shows_no_fold_line() {
        govrun_tui::glyphs::force(Some(false));
        let s = quiet_calls();
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let r = rows(&draw(&s, w, h));
            // The model's words only: no fold line, no call rows.
            assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
            assert!(!r.iter().any(|l| l.contains("tool calls")), "{r:#?}");
            assert!(!r.iter().any(|l| l.contains("● read ·")), "{r:#?}");
            assert!(!r.iter().any(|l| l.contains("✗ read")), "{r:#?}");
            row_with(&r, "Reading the files.");
        }
        // Nothing to pick in the transcript: Tab selects no fold, and Enter
        // opens nothing.
        let mut t = quiet_calls();
        t.on_key(key(KeyCode::Tab));
        assert!(!t.fold_sel);
        t.on_key(key(KeyCode::Enter));
        let r = rows(&draw(&t, 120, 60));
        assert!(!r.iter().any(|l| l.contains("● read ·")), "{r:#?}");
        // `/transcript rows` puts the rows inline.
        t.set_transcript_rows(true);
        let r = rows(&draw(&t, 120, 60));
        row_with(&r, "● read  src/0.rs");
        // Every call is still an item, and the drawer lists it.
        let calls = s
            .items
            .iter()
            .filter(|i| matches!(i, Item::Tool(_)))
            .count();
        assert_eq!(calls, 12);
    }

    #[test]
    fn subagent_calls_count_into_their_parent_step_line() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.begin_turn("split the work");
        s.apply(PaneEvent::Text("Splitting the work.".into()));
        finish(&mut s, "p1", "read", "README.md", "allow");
        s.apply(PaneEvent::ToolStarted(view(
            "a1",
            "agent",
            "agent: explore",
        )));
        for i in 0..23 {
            finish(
                &mut s,
                &format!("x{i}"),
                "explore-1 · read",
                &format!("src/{i}.rs"),
                "allow",
            );
        }
        s.apply(PaneEvent::ToolFinished {
            call: view("a1", "agent", "agent: explore"),
            summary: "started explore-1".into(),
            verdict: "allow".into(),
        });
        s.apply(PaneEvent::Text("Waiting on the explorer.".into()));
        // A late call of the explorer, after the top agent's text: it still
        // counts into the step that started it.
        finish(&mut s, "x23", "explore-1 · grep", "fn x", "allow");
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        row_with(&r, "Waiting on the explorer.");
        assert!(
            !r.iter().any(|l| l.contains("explore-1 · read ·")),
            "{r:#?}"
        );
        // The drawer's Tool Calls lists every call, the explorer's prefixed.
        if !s.sec_open(Sec::Tools) {
            s.toggle_sec(Sec::Tools);
        }
        let d = quiet_drawer(&s, 90);
        assert!(d.iter().any(|l| l.contains("explore-1 · grep")), "{d:#?}");
        assert!(d.iter().any(|l| l.contains("read · README.md")), "{d:#?}");
    }

    #[test]
    fn compaction_notes_are_not_transcript_items_but_the_drawer_shows_the_last_one() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        finish(&mut s, "a", "read", "a.rs", "allow");
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "explore-1 · demoted 1 results this turn, freed 1.7k tokens".into(),
        ));
        // A strategist line that changed nothing is not counted.
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "compress · glob results capped and TOON-encoded (0 → 0 rows)".into(),
        ));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "demoted 3 results this turn, freed 2.8k tokens".into(),
        ));
        assert!(
            !s.items
                .iter()
                .any(|i| matches!(i, Item::Note(govrun_agent::NoteKind::Compaction, _))),
            "{:?}",
            s.items
        );
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("demoted")), "{r:#?}");
        if !s.sec_open(Sec::Context) {
            s.toggle_sec(Sec::Context);
        }
        let d = quiet_drawer(&s, 90);
        assert!(
            d.iter().any(|l| l
                .contains("compaction · last: demoted 3 results, freed 2.8k tokens · 2 this turn")),
            "{d:#?}"
        );
        // The automatic compaction's card stays in the transcript.
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "auto · context: compacted · 84k → 31k · 6 stubs".into(),
        ));
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "auto · context: compacted");
        // The next turn starts its count again.
        s.begin_turn("again");
        let d = quiet_drawer(&s, 90);
        assert!(d.iter().any(|l| l.contains("· 0 this turn")), "{d:#?}");
    }

    #[test]
    fn asks_denials_stuck_and_turn_errors_stay_inline() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("clean up");
        finish(&mut s, "a", "read", "a.rs", "allow");
        // An ask, answered allow.
        s.apply(PaneEvent::ToolStarted(view("b", "bash", "bash · ls")));
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "k".into(),
            subject: "ls -la".into(),
            tool: "bash".into(),
            summary: "bash · ls".into(),
            reason: None,
            decision: None,
        }));
        s.apply(PaneEvent::ToolFinished {
            call: view("b", "bash", "bash · ls"),
            summary: "ok".into(),
            verdict: "allow".into(),
        });
        // A denial.
        s.apply(PaneEvent::ToolStarted(view("c", "bash", "bash · rm")));
        s.apply(PaneEvent::ToolFinished {
            call: ToolCallView {
                result: None,
                subject: "rm -rf build".into(),
                ..view("c", "bash", "bash · rm")
            },
            summary: "blocked by policy rule 1: no deletes".into(),
            verdict: "blocked".into(),
        });
        finish(&mut s, "d", "grep", "fn x", "allow");
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Stuck,
            "stuck: the same read three times".into(),
        ));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Error,
            "provider error: overloaded".into(),
        ));
        let r = rows(&draw(&s, 120, 40));
        // The two plain calls fold; the asked and the blocked call do not.
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        row_with(&r, "bash · ls");
        row_with(&r, "rm -rf build");
        row_with(&r, "blocked");
        row_with(&r, "stuck: the same read three times");
        row_with(&r, "provider error: overloaded");
        assert!(!r.iter().any(|l| l.contains("● read")), "{r:#?}");
        // A `!` command the user ran keeps its row.
        let mut u = PaneState::new(info(true));
        u.transcript_rows = false;
        u.begin_turn("!echo hi");
        finish(&mut u, "user-1", "bash", "echo hi", "allow");
        let r = rows(&draw(&u, 120, 40));
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        row_with(&r, "bash · echo hi");
    }

    #[test]
    fn transcript_rows_shows_every_call_and_is_saved_to_user_config() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_calls();
        s.set_transcript_rows(true);
        let r = rows(&draw(&s, 120, 60));
        // One row per call, the error with its own state word.
        assert_eq!(r.iter().filter(|l| l.contains("● read  src/")).count(), 11);
        let (_, l) = row_with(&r, "read  .govrun/spill/x.txt");
        assert!(l.contains("failed"), "{l}");
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        // A compaction note shows inline again while rows are on.
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "demoted 3 results this turn, freed 2.8k tokens".into(),
        ));
        let r = rows(&draw(&s, 120, 60));
        row_with(&r, "demoted 3 results this turn");
        s.set_transcript_rows(false);
        let r = rows(&draw(&s, 120, 60));
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        assert!(!r.iter().any(|l| l.contains("demoted")), "{r:#?}");
        // Saved as `[ui] transcript` in the user config, the rest kept.
        let text = "default_model = \"m\"\n\n[ui]\nmouse = false # mine\n";
        let out = crate::setup::set_keys(text, "ui", &[("transcript", "rows")]).unwrap();
        assert!(out.contains("mouse = false # mine"), "{out}");
        assert_eq!(govrun_core::config::transcript_rows_from(&out), Ok(true));
        assert!(govrun_core::Config::from_toml_str(&out).is_ok(), "{out}");
        let back = crate::setup::set_keys(&out, "ui", &[("transcript", "quiet")]).unwrap();
        assert_eq!(govrun_core::config::transcript_rows_from(&back), Ok(false));
        // Never from a repository's policy.
        assert!(govrun_govern::Policy::parse("[ui]\ntranscript = \"rows\"\n").is_err());
    }

    // Quiet by default beside the drawer, and the harness lines the drawer
    // already carries.

    /// The transcript's own lines at `w` columns, as text.
    fn tx(s: &PaneState, w: usize) -> Vec<String> {
        s.transcript(w)
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect()
    }

    fn has(lines: &[String], needle: &str) -> bool {
        lines.iter().any(|l| l.contains(needle))
    }

    fn note(s: &mut PaneState, kind: govrun_agent::NoteKind, text: &str) {
        s.apply(PaneEvent::Note(kind, text.into()));
    }

    #[test]
    fn with_no_choice_the_transcript_is_quiet_beside_the_drawer_and_rows_without_it() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_auto = true;
        s.begin_turn("look");
        finish(&mut s, "c0", "read", "src/0.rs", "allow");
        finish(&mut s, "c1", "read", "src/1.rs", "allow");
        s.apply(PaneEvent::Text("Done.".into()));
        // No drawer on screen: nothing else lists the calls, so rows.
        s.drawer = false;
        assert!(has(&tx(&s, 100), "src/0.rs"), "{:#?}", tx(&s, 100));
        // The drawer opens: the transcript goes quiet at once.
        s.open_drawer();
        let q = tx(&s, 100);
        assert!(!has(&q, "src/0.rs"), "{q:#?}");
        assert!(has(&q, "Done."), "{q:#?}");
        // Closing it brings the rows back (the whole session, retroactive).
        s.close_drawer();
        assert!(has(&tx(&s, 100), "src/1.rs"));
    }

    #[test]
    fn an_explicit_choice_always_wins_over_the_default() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_auto = true;
        s.begin_turn("look");
        finish(&mut s, "c0", "read", "src/0.rs", "allow");
        s.open_drawer();
        s.set_transcript_rows(true);
        assert!(!s.transcript_auto);
        assert!(has(&tx(&s, 100), "src/0.rs"), "rows beside the drawer");
        s.close_drawer();
        s.set_transcript_rows(false);
        assert!(!has(&tx(&s, 100), "src/0.rs"), "quiet without the drawer");
    }

    #[test]
    fn bare_transcript_says_where_the_mode_came_from() {
        let mut s = PaneState::new(info(true));
        s.transcript_auto = true;
        s.drawer = true;
        let t = s.transcript_status();
        assert!(t.starts_with("transcript quiet"), "{t}");
        assert!(t.contains("default"), "{t}");
        s.drawer = false;
        let t = s.transcript_status();
        assert!(
            t.starts_with("transcript rows") && t.contains("default"),
            "{t}"
        );
        s.set_transcript_rows(true);
        let t = s.transcript_status();
        assert!(
            t.starts_with("transcript rows") && t.contains("your config"),
            "{t}"
        );
        assert!(!t.contains("default"), "{t}");
    }

    const HELD: &str = "review · held browser_click until the decision model was asked";
    const AGENT_DECIDED: &str = "decided: Should I click? → yes (0.84) · jev · 142 ms · $0.0000";
    const DROPPED: &str =
        "image dropped to make room: a.png · 5 held at most ([images] in the user config)";
    const NOT_SENT: &str = "image not sent: b.png · over the limit of 5 images";

    fn with_harness_lines() -> PaneState {
        use govrun_agent::NoteKind::{Decision, Hint};
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        note(&mut s, Decision, HELD);
        note(&mut s, Decision, AGENT_DECIDED);
        note(&mut s, Hint, DROPPED);
        note(&mut s, Hint, NOT_SENT);
        s
    }

    #[test]
    fn quiet_leaves_out_harness_lines_the_drawer_carries_and_rows_shows_them_again() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = with_harness_lines();
        let q = tx(&s, 120);
        for gone in [HELD, "image dropped", "image not sent"] {
            assert!(!has(&q, gone), "{gone}: {q:#?}");
        }
        // The decision model's answer stays: the drawer shows only a count.
        assert!(has(&q, AGENT_DECIDED), "{q:#?}");
        // The image notes moved to the drawer's Notices.
        let notices: Vec<&str> = s.notices.iter().map(|n| n.text.as_str()).collect();
        assert!(
            notices.iter().any(|n| n.starts_with("image dropped")),
            "{notices:?}"
        );
        assert!(
            notices.iter().any(|n| n.starts_with("image not sent")),
            "{notices:?}"
        );
        // Nothing is lost: rows shows them all, for the whole session.
        s.set_transcript_rows(true);
        let r = tx(&s, 120);
        for back in [HELD, AGENT_DECIDED, "image dropped", "image not sent"] {
            assert!(has(&r, back), "{back}: {r:#?}");
        }
    }

    #[test]
    fn quiet_still_shows_what_the_user_needs() {
        use govrun_agent::NoteKind::{Error, Stuck};
        govrun_tui::glyphs::force(Some(false));
        let mut s = with_harness_lines();
        s.apply(PaneEvent::Text("My words.".into()));
        note(&mut s, Stuck, "stuck: the same read three times");
        note(&mut s, Error, "provider error: overloaded");
        // A question the user asked with /decide keeps its line.
        s.apply(PaneEvent::UserDecided(
            "decided: which module → auth (0.91) · jev · 240 ms · $0.0000".into(),
        ));
        // A decision that got no answer is a failure: shown.
        note(
            &mut s,
            govrun_agent::NoteKind::Decision,
            "decided: which → no answer · 401",
        );
        let q = tx(&s, 120);
        for kept in [
            "My words.",
            "stuck: the same read three times",
            "provider error: overloaded",
            "decided: which module → auth",
            "decided: which → no answer",
        ] {
            assert!(has(&q, kept), "{kept}: {q:#?}");
        }
    }

    #[test]
    fn a_checkpoint_line_is_dropped_when_the_goal_continues_and_kept_otherwise() {
        use govrun_agent::NoteKind::Decision;
        govrun_tui::glyphs::force(Some(false));
        let line = "checkpoint: done against the task → mostly (0.71) · jev";
        // The goal continues: the next item is its muted `continue` line.
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("goal text");
        note(&mut s, Decision, line);
        s.begin_turn("continue the goal");
        s.mute_last_user("goal 1/20 · not met · checkpoint scored mostly · continue");
        let q = tx(&s, 120);
        assert!(!has(&q, "checkpoint:"), "{q:#?}");
        assert!(has(&q, "goal 1/20 · not met"), "{q:#?}");
        s.set_transcript_rows(true);
        assert!(has(&tx(&s, 120), "checkpoint:"));
        // No goal after it (or an ask, or the end): kept.
        let mut e = PaneState::new(info(true));
        e.transcript_rows = false;
        e.begin_turn("plain task");
        note(&mut e, Decision, line);
        assert!(has(&tx(&e, 120), "checkpoint:"));
        e.apply(PaneEvent::Info("goal met · 3 turns".into()));
        assert!(has(&tx(&e, 120), "checkpoint:"));
    }

    // The summary line for a run of calls.

    fn browser_run() -> PaneState {
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("test the page");
        s.apply(PaneEvent::Text("Trying the page.".into()));
        for (i, t) in [
            "browser_click",
            "browser_snapshot",
            "browser_click",
            "browser_wait_for",
            "browser_click",
        ]
        .iter()
        .enumerate()
        {
            finish(
                &mut s,
                &format!("b{i}"),
                &format!("mcp__playwright__{t}"),
                "x",
                "allow",
            );
        }
        finish(&mut s, "d1", "decide", "Should I?", "allow");
        s.apply(PaneEvent::Text("\n\nIt works.".into()));
        s
    }

    #[test]
    fn a_finished_run_of_calls_is_one_muted_summary_line_between_the_texts() {
        govrun_tui::glyphs::force(Some(false));
        let s = browser_run();
        let q = tx(&s, 120);
        let at = q
            .iter()
            .position(|l| l.contains("6 calls · click ×3, snapshot, wait_for, decide"))
            .unwrap_or_else(|| panic!("{q:#?}"));
        let before = q
            .iter()
            .position(|l| l.contains("Trying the page."))
            .unwrap();
        let after = q.iter().position(|l| l.contains("It works.")).unwrap();
        assert!(before < at && at < after, "{q:#?}");
        // Muted, one line, no call rows.
        assert!(!has(&q, "● mcp playwright"), "{q:#?}");
        let ascii = {
            govrun_tui::glyphs::force(Some(true));
            let a = tx(&browser_run(), 120);
            govrun_tui::glyphs::force(Some(false));
            a
        };
        assert!(
            has(&ascii, "6 calls · click x3, snapshot, wait_for, decide"),
            "{ascii:#?}"
        );
    }

    #[test]
    fn the_summary_is_cut_to_sixty_columns_counts_failures_and_is_not_in_rows() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("many");
        s.apply(PaneEvent::Text("Start.".into()));
        for i in 0..12 {
            finish(
                &mut s,
                &format!("t{i}"),
                &format!("tool_number_{i}"),
                "x",
                "allow",
            );
        }
        finish(&mut s, "bad", "read", "gone.txt", "error");
        s.apply(PaneEvent::Text("\n\nEnd.".into()));
        let q = tx(&s, 120);
        let line = q
            .iter()
            .find(|l| l.contains("13 calls"))
            .unwrap_or_else(|| panic!("{q:#?}"));
        assert!(line.trim().chars().count() <= 60, "{line:?}");
        assert!(
            line.contains('…') && line.trim_end().ends_with("1 failed: read"),
            "{line:?}"
        );
        // A failure is counted in the line, not left unsaid.
        let mut f = PaneState::new(info(true));
        f.transcript_rows = false;
        f.begin_turn("one bad");
        finish(&mut f, "a", "read", "a.rs", "allow");
        finish(&mut f, "b", "read", "gone.txt", "error");
        let q = tx(&f, 120);
        assert!(has(&q, "2 calls · read ×2 · 1 failed: read"), "{q:#?}");
        // Rows mode has no summary.
        f.set_transcript_rows(true);
        assert!(!has(&tx(&f, 120), "2 calls"), "{:#?}", tx(&f, 120));
    }

    #[test]
    fn no_summary_for_no_calls_and_none_while_a_call_runs() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("hello");
        s.apply(PaneEvent::Text("Just words.".into()));
        assert!(!has(&tx(&s, 120), "call"), "{:#?}", tx(&s, 120));
        // A call that is running now: the live line carries it.
        s.apply(PaneEvent::ToolStarted(view("r1", "read", "src/a.rs")));
        let q = tx(&s, 120);
        assert!(!has(&q, "1 call"), "{q:#?}");
        assert!(has(&q, "read · src/a.rs"), "the live line: {q:#?}");
    }

    // Review round: refusals inline, failures named, held and not-run
    // calls kept out of the call count.

    fn finish_with(s: &mut PaneState, id: &str, tool: &str, verdict: &str, said: &str) {
        s.apply(PaneEvent::ToolStarted(view(id, tool, "x")));
        s.apply(PaneEvent::ToolFinished {
            call: view(id, tool, "x"),
            summary: said.into(),
            verdict: verdict.into(),
        });
    }

    #[test]
    fn harness_refusals_stay_inline_and_are_not_counted_as_failed_calls() {
        govrun_tui::glyphs::force(Some(false));
        for said in [
            "error: arguments not accepted: \"files\" must be a list of text",
            "error: Approach",
            "error: Fence: outside the workspace",
        ] {
            let mut s = PaneState::new(info(true));
            s.transcript_rows = false;
            s.begin_turn("go");
            finish(&mut s, "a", "read", "a.rs", "allow");
            finish_with(&mut s, "b", "zzrefused", "error", said);
            let q = tx(&s, 120);
            // Its own line, not folded into the summary.
            assert!(
                q.iter()
                    .any(|l| l.contains("zzrefused") && !l.contains("calls")),
                "{said}: {q:#?}"
            );
            assert!(has(&q, "1 call · read"), "{said}: {q:#?}");
            assert!(!has(&q, "failed"), "{said}: {q:#?}");
        }
    }

    #[test]
    fn failed_calls_are_named_in_the_summary_tail() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        finish(&mut s, "a", "read", "a.rs", "allow");
        finish(&mut s, "b", "read", "gone.txt", "error");
        assert!(
            has(&tx(&s, 120), "2 calls · read ×2 · 1 failed: read"),
            "{:#?}",
            tx(&s, 120)
        );
        let mut m = PaneState::new(info(true));
        m.transcript_rows = false;
        m.begin_turn("go");
        finish(&mut m, "a", "read", "a.rs", "allow");
        finish(&mut m, "b", "grep", "x", "error");
        finish(&mut m, "c", "read", "gone.txt", "error");
        let q = tx(&m, 120);
        assert!(
            has(&q, "3 calls · read ×2, grep · 2 failed: grep, read"),
            "{q:#?}"
        );
    }

    #[test]
    fn held_and_not_run_calls_do_not_read_as_calls_that_ran() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        finish(&mut s, "a", "read", "a.rs", "allow");
        finish_with(
            &mut s,
            "b",
            "edit",
            "held",
            "held · review: ask the decision model first",
        );
        finish_with(&mut s, "c", "bash", "not run", "not run");
        let q = tx(&s, 120);
        assert!(has(&q, "1 call · read · 1 held · 1 not run"), "{q:#?}");
    }

    #[test]
    fn a_call_cut_by_ctrl_c_leaves_a_correct_summary() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        s.apply(PaneEvent::Text("Working.".into()));
        finish(&mut s, "a", "read", "a.rs", "allow");
        finish_with(&mut s, "b", "bash", "not run", "not run");
        // A call the stop left without a result is not run either.
        s.apply(PaneEvent::ToolStarted(view("c", "grep", "x")));
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Error,
            "interrupted · you".into(),
        ));
        s.apply(PaneEvent::TurnDone {
            stop: "interrupted".into(),
            totals: Default::default(),
        });
        let q = tx(&s, 120);
        assert!(has(&q, "1 call · read · 2 not run"), "{q:#?}");
    }

    #[test]
    fn building_the_transcript_reads_the_shared_leads_once() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        for i in 0..30 {
            s.apply(PaneEvent::Text(format!("Step {i}.")));
            finish(
                &mut s,
                &format!("c{i}"),
                "mcp__playwright__browser_click",
                "x",
                "allow",
            );
            finish(
                &mut s,
                &format!("d{i}"),
                "mcp__playwright__browser_snapshot",
                "x",
                "allow",
            );
            s.apply(PaneEvent::Text(String::new()));
        }
        let before = crate::pane::leads_calls();
        let q = tx(&s, 120);
        assert_eq!(
            q.iter()
                .filter(|l| l.contains("2 calls · click, snapshot"))
                .count(),
            30
        );
        assert_eq!(crate::pane::leads_calls() - before, 1);
    }

    #[test]
    fn the_summary_never_runs_past_a_very_narrow_pane() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        finish(&mut s, "a", "read", "a.rs", "allow");
        finish(&mut s, "b", "read_the_long_one", "gone.txt", "error");
        for w in [10usize, 14, 20] {
            for l in tx(&s, w).iter().filter(|l| l.contains("call")) {
                assert!(
                    unicode_width::UnicodeWidthStr::width(l.as_str()) <= w,
                    "{w}: {l:?}"
                );
            }
        }
    }

    #[test]
    fn image_notes_reach_notices_in_either_mode() {
        for rows in [true, false] {
            let mut r = PaneState::new(info(true));
            r.transcript_rows = rows;
            note(&mut r, govrun_agent::NoteKind::Hint, DROPPED);
            assert_eq!(r.notices.len(), 1, "rows={rows}");
        }
    }

    #[test]
    fn a_mode_change_moves_the_reader_to_the_bottom_and_the_g_undo_settles() {
        let mut s = PaneState::new(info(true));
        s.transcript_auto = true;
        s.drawer = false;
        s.scroll = 7;
        s.open_drawer();
        assert_eq!(s.scroll, 0, "a changed layout keeps no stale offset");
        // `g` then another key undoes the toggle through the same path.
        s.close_drawer();
        s.on_key(key(KeyCode::Char('g')));
        assert!(s.drawer);
        s.scroll = 5;
        s.fold_sel = true;
        s.on_key(key(KeyCode::Char('x')));
        assert!(!s.drawer);
        assert!(!s.fold_sel && s.scroll == 0, "{} {}", s.fold_sel, s.scroll);
    }

    // Second review round.

    #[test]
    fn a_tools_own_egress_refusal_stays_inline() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        finish(&mut s, "a", "read", "a.rs", "allow");
        finish_with(&mut s, "b", "zzfetch", "error", "error: EgressDenied");
        let q = tx(&s, 120);
        assert!(
            q.iter()
                .any(|l| l.contains("zzfetch") && !l.contains("calls")),
            "{q:#?}"
        );
        assert!(!has(&q, "failed"), "{q:#?}");
    }

    #[test]
    fn an_interrupted_turns_summary_stays_while_the_next_turn_runs() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("first");
        s.apply(PaneEvent::Text("Working.".into()));
        s.apply(PaneEvent::ToolStarted(view("c", "grep", "x")));
        s.apply(PaneEvent::TurnDone {
            stop: "interrupted".into(),
            totals: Default::default(),
        });
        s.begin_turn("second");
        assert!(s.running);
        let q = tx(&s, 120);
        assert!(has(&q, "1 not run"), "{q:#?}");
    }

    #[test]
    fn an_image_note_is_never_lost_to_a_later_mode_change() {
        let mut s = PaneState::new(info(true));
        s.transcript_auto = true;
        s.drawer = false;
        note(&mut s, govrun_agent::NoteKind::Hint, DROPPED);
        s.open_drawer();
        assert!(!has(&tx(&s, 120), "image dropped"));
        assert_eq!(s.notices.len(), 1);
    }

    #[test]
    fn a_long_tail_cuts_the_names_and_never_doubles_the_separator() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        for (i, t) in [
            "aaaa_long_tool_one",
            "bbbb_long_tool_two",
            "cccc_long_tool_six",
        ]
        .iter()
        .enumerate()
        {
            finish(&mut s, &format!("f{i}"), t, "x", "error");
        }
        let q = tx(&s, 40);
        let line = q
            .iter()
            .find(|l| l.contains("call"))
            .unwrap_or_else(|| panic!("{q:#?}"));
        assert!(!line.contains("·  ·"), "{line:?}");
        assert!(line.contains("3 failed"), "{line:?}");
    }

    #[test]
    fn names_cannot_fake_a_count_in_the_summary() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("go");
        finish(&mut s, "a", "evil ×40, x", "allow", "x");
        let q = tx(&s, 120);
        let line = q
            .iter()
            .find(|l| l.contains("1 call"))
            .unwrap_or_else(|| panic!("{q:#?}"));
        assert!(!line.contains('×') && !line.contains(','), "{line:?}");
    }

    #[test]
    fn replay_and_summary_still_list_every_call() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_calls();
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "demoted 3 results this turn, freed 2.8k tokens".into(),
        ));
        // Quiet changes the drawing only: every call stays an item with its
        // verdict, so the drawer, the receipt and the counts see them all.
        let calls: Vec<&crate::pane::ToolRow> = s
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Tool(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 12);
        assert_eq!(s.recorded, 12);
        assert!(calls.iter().all(|r| r.verdict.is_some()));
        if !s.sec_open(Sec::Tools) {
            s.toggle_sec(Sec::Tools);
        }
        let d = quiet_drawer(&s, 90);
        let listed = d.iter().filter(|l| l.contains("read · ")).count();
        assert_eq!(listed, 12, "{d:#?}");
        // A resumed session's replay is the conversation, as before.
        let mut r = PaneState::new(info(true));
        r.apply(PaneEvent::Replay {
            rows: vec![crate::observer::ReplayRow {
                user: "look around".into(),
                answer: "Done.".into(),
            }],
            turns: 1,
        });
        let shown = rows(&draw(&r, 120, 40));
        row_with(&shown, "look around");
        row_with(&shown, "Done.");
    }

    // Task 97 review fixes.

    #[test]
    fn a_subagent_name_used_again_next_turn_counts_into_that_turn() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        for (turn, calls) in [("first", 3usize), ("second", 5)] {
            s.begin_turn(turn);
            s.apply(PaneEvent::Text(format!("Starting the {turn} explorer.")));
            let a = format!("a-{turn}");
            s.apply(PaneEvent::ToolStarted(view(&a, "agent", "agent: explore")));
            for i in 0..calls {
                finish(
                    &mut s,
                    &format!("{turn}{i}"),
                    "explore-1 · read",
                    &format!("src/{i}.rs"),
                    "allow",
                );
            }
            s.apply(PaneEvent::ToolFinished {
                call: view(&a, "agent", "agent: explore"),
                summary: "done".into(),
                verdict: "allow".into(),
            });
            s.apply(PaneEvent::Text("Done.".into()));
            s.apply(PaneEvent::TurnDone {
                stop: "end_turn".into(),
                totals: Default::default(),
            });
        }
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        row_with(&r, "Starting the first explorer.");
        row_with(&r, "Starting the second explorer.");
        // A member started without waiting is tied to its call by name,
        // even when its first row comes after the top agent's text.
        let mut w = PaneState::new(info(false));
        w.begin_turn("go");
        finish(&mut w, "p", "read", "a.rs", "allow");
        w.apply(PaneEvent::Text("Next.".into()));
        w.apply(PaneEvent::ToolStarted(view("a", "agent", "agent: look")));
        w.apply(PaneEvent::ToolFinished {
            call: view("a", "agent", "agent: look"),
            summary: "agent look-1 · started · use agent_wait to collect".into(),
            verdict: "allow".into(),
        });
        w.apply(PaneEvent::Text("Waiting.".into()));
        finish(&mut w, "l", "look-1 · read", "b.rs", "allow");
        let r = rows(&draw(&w, 120, 40));
        assert!(!r.iter().any(|l| l.contains("g shows them")), "{r:#?}");
        row_with(&r, "Waiting.");
    }

    #[test]
    fn a_bang_command_row_stays_inline_when_quiet() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        s.transcript_rows = false;
        s.begin_turn("!ls");
        finish(&mut s, "user-abc", "bash", "ls", "allow");
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "● bash · ls");
        // Under the mascot block, whose claim names every tool call.
        assert!(
            !r[MASCOT_MIN_ROWS as usize..]
                .iter()
                .any(|l| l.contains("tool call")),
            "{r:#?}"
        );
    }

    #[test]
    fn what_compact_says_outside_a_turn_stays_inline_when_quiet() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(true));
        assert!(!s.running);
        s.apply(PaneEvent::Note(
            govrun_agent::NoteKind::Compaction,
            "summarizer timed out after 100ms: heuristic summary".into(),
        ));
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "summarizer timed out after 100ms");
    }

    // The drawer is a pinned panel; the input keeps the keys.

    #[test]
    fn typing_with_the_drawer_open_keeps_it_open_and_fills_the_input() {
        let mut s = PaneState::new(info(false));
        let t0 = std::time::Instant::now();
        s.on_key_at(key(KeyCode::Char('g')), t0);
        assert!(s.drawer && !s.drawer_focus);
        // Typed after a look at the drawer (past `G_WORD`): no Esc needed.
        let later = t0 + std::time::Duration::from_secs(1);
        for c in "fix the build".chars() {
            s.on_key_at(key(KeyCode::Char(c)), later);
        }
        assert!(s.drawer);
        assert_eq!(s.input, "fix the build");
        // Backspace and Esc act on the input as with the drawer closed.
        s.on_key(key(KeyCode::Backspace));
        assert_eq!(s.input, "fix the buil");
        s.on_key(key(KeyCode::Esc));
        assert!(s.drawer && s.input.is_empty());
        // The drawer still draws beside the transcript, the cursor in the
        // input.
        let r = rows(&draw(&s, 120, 40));
        let (_, g) = row_with(&r, "Governance");
        assert!(col_of(g, "Governance") >= 80, "{g:?}");
    }

    #[test]
    fn enter_with_the_drawer_open_sends_the_task_and_keeps_the_drawer() {
        let mut s = PaneState::new(info(false));
        let t0 = std::time::Instant::now();
        s.on_key_at(key(KeyCode::Char('g')), t0);
        let later = t0 + std::time::Duration::from_secs(1);
        for c in "list the files".chars() {
            s.on_key_at(key(KeyCode::Char(c)), later);
        }
        assert_eq!(
            s.on_key(key(KeyCode::Enter)),
            PaneAction::Submit("list the files".into())
        );
        assert!(s.drawer && !s.drawer_focus);
    }

    #[test]
    fn tab_on_an_empty_input_moves_focus_into_the_drawer_and_back() {
        use crate::pane::{Sec, Stop};
        let mut s = quiet_turn();
        s.on_key(key(KeyCode::Char('g')));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Tools)));
        // The input has the keys: Down is history, the cursor stays.
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Tools)));
        s.on_key(key(KeyCode::Tab));
        assert!(s.drawer_focus);
        // No tool row is picked while the drawer takes Tab.
        assert_eq!(s.selected, None);
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Timeline)));
        s.on_key(key(KeyCode::Tab));
        assert!(s.drawer && !s.drawer_focus);
        // Esc gives the keys back too.
        s.on_key(key(KeyCode::Tab));
        s.on_key(key(KeyCode::Esc));
        assert!(s.drawer && !s.drawer_focus);
        // A plain letter gives them back and types itself.
        s.on_key(key(KeyCode::Tab));
        s.on_key(key(KeyCode::Char('x')));
        assert!(s.drawer && !s.drawer_focus);
        assert_eq!(s.input, "x");
        // Tab with text keeps its meaning: no focus moves.
        s.on_key(key(KeyCode::Tab));
        assert!(!s.drawer_focus);
        // Slash completion still wins.
        s.input = "/cle".into();
        s.on_key(key(KeyCode::Tab));
        assert_eq!(s.input, "/clear ");
        assert!(!s.drawer_focus);
        // With the drawer closed Tab picks a tool row as before (with the
        // rows inline: the quiet transcript has none to pick).
        s.transcript_rows = true;
        s.input.clear();
        s.on_key(key(KeyCode::Char('g')));
        assert!(!s.drawer);
        s.on_key(key(KeyCode::Tab));
        assert!(!s.drawer_focus);
        assert!(s.selected.is_some());
    }

    #[test]
    fn j_and_k_type_into_the_input_unless_the_drawer_has_focus() {
        use crate::pane::{Sec, Stop};
        let mut s = quiet_turn();
        let t0 = std::time::Instant::now();
        s.on_key_at(key(KeyCode::Char('g')), t0);
        let later = t0 + std::time::Duration::from_secs(1);
        for c in ['j', 'k', ' ', 'j'] {
            s.on_key_at(key(KeyCode::Char(c)), later);
        }
        assert_eq!(s.input, "jk j");
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Tools)));
        s.input.clear();
        s.on_key(key(KeyCode::Tab));
        s.on_key(key(KeyCode::Char('j')));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Timeline)));
        s.on_key(key(KeyCode::Char('k')));
        assert_eq!(s.gov_at, Some(Stop::Header(Sec::Tools)));
        // Space and Enter open a section while the drawer has the keys.
        s.on_key(key(KeyCode::Char('j')));
        s.on_key(key(KeyCode::Char(' ')));
        assert!(s.sec_open(Sec::Timeline));
        s.on_key(key(KeyCode::Enter));
        assert!(!s.sec_open(Sec::Timeline));
        assert!(s.input.is_empty() && s.drawer_focus);
    }

    #[test]
    fn the_drawer_survives_clear_resize_and_a_turn() {
        let mut s = quiet_turn();
        s.on_key(key(KeyCode::Char('g')));
        s.on_key(key(KeyCode::Tab));
        // A turn: begun and done.
        s.begin_turn("again");
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: crate::observer::Totals {
                turns: 2,
                ..crate::observer::Totals::default()
            },
        });
        assert!(s.drawer);
        // An ask comes and is answered.
        s.apply(PaneEvent::Ask(AskView {
            ask_id: "a1".into(),
            subject: String::new(),
            tool: "bash".into(),
            summary: "rm -rf build".into(),
            reason: None,
            decision: None,
        }));
        s.answered("a1", false);
        assert!(s.drawer);
        // Resizes: beside at 120, over the transcript at 80, beside again.
        for (w, h) in [(120u16, 40u16), (80, 24), (60, 16), (120, 40)] {
            let r = rows(&draw(&s, w, h));
            row_with(&r, "Tool Calls");
        }
        // `/clear`: a new session, the drawer at its top.
        s.clear_session(&crate::observer::Cleared {
            old_task: uuid::Uuid::nil(),
            old_session: s.info.session.clone(),
            new_task: uuid::Uuid::nil(),
            session: s.info.session.clone(),
            receipt_error: None,
        });
        assert!(s.drawer);
        assert_eq!(
            s.gov_at,
            Some(crate::pane::Stop::Header(crate::pane::Sec::Tools))
        );
        row_with(&rows(&draw(&s, 120, 40)), "Governance");
        // The keys stay where they were (in the drawer); Tab gives them
        // back, then the keys card and the palette open over it and leave
        // it open.
        assert!(s.drawer_focus);
        s.on_key(key(KeyCode::Tab));
        assert!(!s.drawer_focus);
        s.on_key(key(KeyCode::Char('?')));
        assert!(s.keys_open && s.drawer);
        s.on_key(key(KeyCode::Esc));
        assert!(!s.keys_open && s.drawer);
        s.on_key(key(KeyCode::Char('/')));
        assert!(s.cmd_list().is_some() && s.drawer);
    }

    #[test]
    fn an_open_command_list_keeps_the_drawers_title_row() {
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(80, 24), (120, 40)] {
            let mut s = quiet_turn();
            s.drawer = true;
            s.on_key(key(KeyCode::Char('/')));
            let r = rows(&draw(&s, w, h));
            row_with(&r, "Governance");
            row_with(&r, "/model");
            row_with(&r, "approvals on");
        }
    }

    #[test]
    fn the_command_list_sits_between_the_input_box_and_the_status_line() {
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(80, 24), (120, 40)] {
            let mut s = quiet_turn();
            s.on_key(key(KeyCode::Char('/')));
            let r = rows(&draw(&s, w, h));
            let (bottom, _) = row_with(&r, "╰");
            let (first, _) = row_with(&r, "/model");
            let (more, _) = row_with(&r, "more");
            let (status, _) = row_with(&r, "approvals on");
            assert_eq!(first, bottom + 1, "{w}x{h}: list starts under the box");
            assert!(more < status, "{w}x{h}: list ends over the status line");
        }
    }

    #[test]
    fn the_footer_names_the_drawer_keys_only_while_it_has_focus() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_turn();
        s.on_key(key(KeyCode::Char('g')));
        let f = footer_text(&s);
        assert!(f.contains("g close"), "{f}");
        assert!(f.contains("Tab drawer"), "{f}");
        assert!(!f.contains("↑/↓ move"), "{f}");
        s.on_key(key(KeyCode::Tab));
        let f = footer_text(&s);
        assert!(
            f.ends_with("↑/↓ move   Enter open   Tab back   g close"),
            "{f}"
        );
        s.on_key(key(KeyCode::Tab));
        assert!(!footer_text(&s).contains("↑/↓ move"));
        // Closed, the plain hints.
        s.on_key(key(KeyCode::Char('g')));
        let f = footer_text(&s);
        assert!(!f.contains("g close") && f.contains("Enter send"), "{f}");
    }

    // ---- the full mascot stays at the top ----

    /// Where the block's face sits: its eyes row and that row's column.
    fn block_face_at(r: &[String]) -> (usize, usize) {
        let eyes = compact_welcome_face_row(2, REST, Pal(false)).to_string();
        let eyes = eyes.trim();
        let (y, row) = row_with(r, eyes);
        (y, col_of(row, eyes))
    }

    fn done_turn(s: &mut PaneState, prompt: &str) {
        s.begin_turn(prompt);
        s.apply(PaneEvent::Text("Done.".into()));
        s.apply(PaneEvent::TurnDone {
            stop: "end_turn".into(),
            totals: s.totals.clone(),
        });
        s.reaction = None;
    }

    #[test]
    fn the_mascot_block_shows_after_the_first_prompt_at_120x40() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        done_turn(&mut s, "hello there");
        assert!(!fresh(&s));
        let r = rows(&draw(&s, 120, 40));
        // The face's four rows at the gutter, the wordmark row beside it.
        for i in 0..MASCOT_MIN_ROWS as usize {
            let face = compact_welcome_face_row(i, REST, Pal(false)).to_string();
            assert_eq!(&r[i][2..2 + face.len()], face, "{r:#?}");
        }
        assert!(head_of(&r[0]).starts_with("◆ GovRun 0.1.0"), "{r:#?}");
        // One blank row, then the transcript under the block.
        assert_eq!(r[MASCOT_MIN_ROWS as usize].trim(), "", "{r:#?}");
        let (uy, _) = row_with(&r, "› hello there");
        assert!(uy > MASCOT_MIN_ROWS as usize, "{r:#?}");
        // The old one-row header is gone: the wordmark shows once.
        assert_eq!(r.iter().filter(|l| l.contains("◆ GovRun")).count(), 1);
    }

    #[test]
    fn the_byline_sits_in_the_top_line_and_shrinks_before_it_goes() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        let byline = "◆ GovRun 0.1.0 · harness by SecureVector";
        // Without colour the block's top is the one-row header, fresh and
        // after a turn; the row under the face stays blank.
        for turn in [false, true] {
            if turn {
                done_turn(&mut s, "hello there");
            }
            let r = rows(&draw(&s, 120, 40));
            assert_eq!(head_of(&r[0]), byline, "{r:#?}");
            assert_eq!(r[MASCOT_MIN_ROWS as usize].trim(), "", "{r:#?}");
        }
        // With colour: `SecureVector` in the accent, `harness by` muted.
        let mut c = PaneState::new(info(false));
        c.info.color = true;
        let b = draw(&c, 120, 40);
        let r = rows(&b);
        let y = r.iter().position(|l| l.contains("harness by")).unwrap() as u16;
        let at = col_of(&r[y as usize], "harness by") as u16;
        assert_eq!(b[(at, y)].fg, govrun_tui::theme::themed(MUTED));
        let at = col_of(&r[y as usize], "SecureVector") as u16;
        assert_eq!(b[(at, y)].fg, govrun_tui::theme::themed(ACCENT));
        // The byline shrinks before it goes: the full form, then
        // `by SecureVector`, then the version alone, then the name.
        let width_of_line = |w: usize| {
            let (l, _) = header_spans(&s, w, Pal(false));
            l.iter().map(|x| x.content.to_string()).collect::<String>()
        };
        let full = byline.chars().count();
        assert_eq!(width_of_line(full), byline);
        assert_eq!(width_of_line(full - 1), "◆ GovRun 0.1.0 · by SecureVector");
        assert_eq!(width_of_line(20), "◆ GovRun 0.1.0");
        assert_eq!(width_of_line(10), "◆ GovRun");
        // The one-row header path (under 30 rows) is the same line.
        let r = rows(&draw(&s, 120, 29));
        assert!(head_of(&r[0]).contains("harness by SecureVector"), "{r:#?}");
    }

    #[test]
    fn the_face_does_not_move_between_the_welcome_and_the_first_turn() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        let before = rows(&draw(&s, 120, 40));
        let at_welcome = block_face_at(&before);
        done_turn(&mut s, "go");
        let after = rows(&draw(&s, 120, 40));
        assert_eq!(block_face_at(&after), at_welcome, "{after:#?}");
        assert_eq!(at_welcome, (2, 2 + 2), "{before:#?}");
        // Every face row the same cells in both frames.
        for y in 0..MASCOT_MIN_ROWS as usize {
            assert_eq!(
                before[y][..2 + WELCOME_FACE_COLS],
                after[y][..2 + WELCOME_FACE_COLS],
                "row {y}"
            );
        }
        // The top block is the same four rows before and after a task.
        for y in 0..MASCOT_MIN_ROWS as usize {
            assert_eq!(before[y], after[y], "row {y}");
        }
    }

    #[test]
    fn the_block_collapses_to_the_one_row_header_under_30_rows_or_80_columns() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        done_turn(&mut s, "go");
        for (w, h) in [(120u16, 29u16), (79, 40), (80, 24), (60, 20)] {
            assert!(!mascot_block_shows(&s, Rect::new(0, 0, w, h)));
            let r = rows(&draw(&s, w, h));
            assert_eq!(col_of(&r[0], "◆"), 2, "{w}x{h}: {r:#?}");
            assert_eq!(r[1].trim(), "", "{w}x{h}: {r:#?}");
            assert!(!r.iter().any(|l| l.contains(".-----.")), "{w}x{h}");
            // The face is the status line's alone.
            assert!(
                r.iter().rev().take(3).any(|l| l.contains(FACE.trim())),
                "{w}x{h}: {r:#?}"
            );
        }
        for (w, h) in [(80u16, 30u16), (120, 40), (180, 45)] {
            assert!(mascot_block_shows(&s, Rect::new(0, 0, w, h)));
            let r = rows(&draw(&s, w, h));
            assert!(r[1].contains(".-----."), "{w}x{h}: {r:#?}");
        }
        // Off with the mascot, and off outside the harness's own screen.
        let mut off = s.clone();
        off.info.mascot = false;
        assert!(!mascot_block_shows(&off, Rect::new(0, 0, 120, 40)));
        let mut pane = s.clone();
        pane.info.standalone = false;
        assert!(!mascot_block_shows(&pane, Rect::new(0, 0, 120, 40)));
        // A launcher tile mirrors the harness frame where it is big enough.
        let mut tile = s;
        tile.info.standalone = false;
        tile.info.tile = true;
        assert!(mascot_block_shows(&tile, Rect::new(0, 0, 120, 40)));
        assert!(!mascot_block_shows(&tile, Rect::new(0, 0, 83, 24)));
    }

    #[test]
    fn the_block_beside_the_face_is_the_wordmark_and_the_byline_only() {
        govrun_tui::glyphs::force(Some(false));
        let wm = 2 + WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP;
        let [top, bottom] = govrun_tui::BLOCK_ROWS;
        let mut fresh_s = PaneState::new(info(false));
        fresh_s.info.color = true;
        let mut turned_s = turned(false);
        turned_s.info.color = true;
        turned_s.reaction = None;
        turned_s.decision = Some("jev-latest".into());
        // The same four rows before and after a task.
        for s in [&fresh_s, &turned_s] {
            let r = rows(&draw(s, 120, 40));
            let text = |y: usize| r[y].chars().skip(wm).collect::<String>();
            assert_eq!(text(0).trim(), "", "{r:#?}");
            assert_eq!(text(1).trim(), top, "{r:#?}");
            assert_eq!(text(2).trim(), bottom, "{r:#?}");
            assert_eq!(text(3).trim(), "0.1.0 · harness by SecureVector", "{r:#?}");
            let block = (0..4).map(text).collect::<String>();
            for gone in [
                "claude",
                "watch only",
                "approvals",
                "recorded",
                "turn",
                "type a task",
            ] {
                assert!(!block.contains(gone), "{gone}: {r:#?}");
            }
        }
        // Colours: the version secondary, `harness by` muted, the name accent.
        let b = draw(&fresh_s, 120, 40);
        let r = rows(&b);
        let col = |needle: &str| col_of(&r[3], needle) as u16;
        let col1 = |needle: &str| col_of(&r[1], needle) as u16;
        assert_eq!(
            b[(col("0.1.0"), 3)].fg,
            govrun_tui::theme::themed(SECONDARY)
        );
        assert_eq!(
            b[(col("harness by"), 3)].fg,
            govrun_tui::theme::themed(MUTED)
        );
        assert_eq!(
            b[(col("SecureVector"), 3)].fg,
            govrun_tui::theme::themed(ACCENT)
        );
        assert_eq!(b[(col1("█▀▀"), 1)].fg, govrun_tui::theme::themed(ACCENT));
        // `N waiting` stays at the right gutter on row 1.
        let mut w = PaneState::new(info(false));
        w.info.color = true;
        w.apply(PaneEvent::Ask(ask_view("a1")));
        let r = rows(&draw(&w, 120, 40));
        assert!(r[1].trim_end().ends_with("1 waiting"), "{r:#?}");
        assert!(r[1].contains(top), "{r:#?}");
        // Without colour, the one-row header leads and the rows under it are empty.
        let plain = PaneState::new(info(false));
        let r = rows(&draw(&plain, 120, 40));
        let text = |y: usize| r[y].chars().skip(wm).collect::<String>();
        assert_eq!(text(0).trim(), "◆ GovRun 0.1.0 · harness by SecureVector");
        assert_eq!(text(1).trim(), "");
        // Too narrow beside the face (under 24 columns of text): the header ladder.
        let block = block_text_rows(&fresh_s, 23, Pal(true));
        let row1: String = block[0].0.iter().map(|x| x.content.as_ref()).collect();
        assert!(row1.starts_with("◆ GovRun"), "{row1}");
        assert!(block[1].0.is_empty() && block[2].0.is_empty() && block[3].0.is_empty());
    }

    #[test]
    fn the_welcome_setup_lines_align_with_the_text_column_and_drop_the_launcher_hint() {
        govrun_tui::glyphs::force(Some(false));
        let wm = 2 + WELCOME_FACE_COLS + govrun_tui::WELCOME_GAP;
        let mode = mode_welcome(false, false).unwrap();
        // Beside the block: the setup lines start at the text column of the
        // wordmark and the byline, one blank row after the block's fourth.
        let mut i = info(false);
        i.color = true;
        i.launcher = true;
        let mut s = PaneState::new(i);
        s.search_keyless = true;
        let b = draw(&s, 120, 40);
        let r = rows(&b);
        assert_eq!(r[4].trim(), "", "{r:#?}");
        assert_eq!(col_of(&r[3], "0.1.0"), wm, "{r:#?}");
        let (my, mrow) = row_with(&r, mode);
        assert_eq!(my, 5, "{r:#?}");
        assert_eq!(col_of(mrow, mode), wm);
        let (ky, krow) = row_with(&r, KEYLESS_WELCOME);
        assert_eq!(col_of(krow, KEYLESS_WELCOME), wm, "{r:#?}");
        assert!(ky > my);
        assert_eq!(
            b[(wm as u16, my as u16)].fg,
            govrun_tui::theme::themed(MUTED)
        );
        assert_eq!(
            b[(wm as u16, ky as u16)].fg,
            govrun_tui::theme::themed(MUTED)
        );
        // The launcher hint is gone; the search notice only while keyless.
        assert!(
            !r.iter()
                .any(|l| l.contains(govrun_tui::brand::GROW_WELCOME)),
            "{r:#?}"
        );
        s.search_keyless = false;
        let r = rows(&draw(&s, 120, 40));
        assert!(!r.iter().any(|l| l.contains(KEYLESS_WELCOME)), "{r:#?}");
        row_with(&r, mode);
        // No block (no face): they start at the gutter, like the one-row header.
        for (w, h) in [(120u16, 40u16), (90, 24)] {
            let mut i = info(false);
            i.mascot = false;
            let mut s = PaneState::new(i);
            s.search_keyless = true;
            let r = rows(&draw(&s, w, h));
            for line in [mode, KEYLESS_WELCOME] {
                let (_, l) = row_with(&r, line);
                assert_eq!(col_of(l, line), 2, "{w}x{h}: {r:#?}");
            }
            assert_eq!(col_of(&r[0], "◆"), 2);
            assert!(
                !r.iter()
                    .any(|l| l.contains(govrun_tui::brand::GROW_WELCOME)),
                "{w}x{h}: {r:#?}"
            );
        }
    }

    #[test]
    fn the_status_row_carries_the_context_bar() {
        govrun_tui::glyphs::force(Some(false));
        let s = turned(false);
        let r = rows(&draw(&s, 120, 40));
        assert!(
            r.iter()
                .any(|l| l.contains("context [#####.....] 41% of 200k")),
            "{r:#?}"
        );
        // With colour: the bar cells, in the band the context share sets.
        let spans = status_spans(&s, 116, Pal(true));
        let bar = spans
            .iter()
            .find(|x| x.content.starts_with("context "))
            .unwrap();
        assert!(bar.content.contains('▰'), "{}", bar.content);
        assert_eq!(
            bar.style.fg,
            context_bar_span(&s, Pal(true)).unwrap().style.fg
        );
        // Narrow, the bar goes before the percentage.
        let narrow = status_line_text(&s, 64);
        assert!(
            narrow.contains("context 41%") && !narrow.contains('['),
            "{narrow}"
        );
    }

    #[test]
    fn the_pinned_drawer_and_the_quiet_transcript_lay_out_under_the_block() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = quiet_turn();
        s.transcript_rows = false;
        s.on_key(key(KeyCode::Char('g')));
        assert!(
            s.drawer && !s.drawer_focus,
            "pinned: the input keeps the keys"
        );
        for (w, h) in [(120u16, 40u16), (180, 45), (80, 30)] {
            let r = rows(&draw(&s, w, h));
            let top = MASCOT_MIN_ROWS + 1;
            let hits = s.hits.borrow();
            assert_eq!(hits.transcript.y, top, "{w}x{h}");
            let d = hits.drawer.expect("drawer drawn");
            assert!(d.y >= top, "{w}x{h}: {d:?}");
            drop(hits);
            // The block is whole above both.
            assert!(r[1].contains(".-----."), "{w}x{h}: {r:#?}");
            assert!(head_of(&r[0]).starts_with("◆ GovRun"), "{w}x{h}: {r:#?}");
            // Beside the drawer (from 100 columns) the quiet transcript
            // shows too; narrower the drawer covers it, under the block.
            if w >= DRAWER_SIDE_COLS {
                let (uy, _) = row_with(&r, "› list the files");
                assert!(uy >= top as usize, "{w}x{h}: {r:#?}");
            } else {
                assert_eq!(d.y, top, "{w}x{h}");
            }
        }
    }

    #[test]
    fn the_block_head_follows_the_status_face() {
        govrun_tui::glyphs::force(Some(false));
        let mut i = info(false);
        i.animate = true;
        let mut s = PaneState::new(i);
        done_turn(&mut s, "go");
        assert!(!s.running);
        // The turn ended: the head shows what the status line shows.
        assert_eq!(block_face(&s).0, s.warden().0);
        // Idle: the blink moves the eye row only, inside the face's cells.
        s.reaction = None;
        let blink = govrun_mascot::BLINK_EVERY - 1;
        let at = |s: &PaneState, tick: u32| {
            let mut s = s.clone();
            s.wait_tick = tick;
            rows(&draw(&s, 120, 40))
        };
        let rest = at(&s, 0);
        let shut = at(&s, blink);
        assert_eq!(rest[0], shut[0], "the antennae never move");
        assert_ne!(rest[2], shut[2]);
        let (a, b): (Vec<char>, Vec<char>) = (rest[2].chars().collect(), shut[2].chars().collect());
        for x in 0..a.len() {
            if a[x] != b[x] {
                assert!((2..2 + WELCOME_FACE_COLS).contains(&x), "col {x}");
            }
        }
        s.wait_tick = blink;
        assert_eq!(block_face(&s), (WardenState::Idle, blink));
        // Still (`GOVRUN_MASCOT=still`): the rest frame.
        s.info.animate = false;
        assert_eq!(block_face(&s), REST);
        // Busy: thinking, then an ask held still.
        let mut busy = PaneState::new(info(false));
        busy.begin_turn("go");
        assert_eq!(block_face(&busy).0, WardenState::Waiting);
        busy.apply(PaneEvent::Ask(ask_view("a1")));
        assert_eq!(block_face(&busy), (WardenState::Ask, 0));
    }

    #[test]
    fn the_context_bar_fills_by_tenths_and_colours_by_threshold() {
        govrun_tui::glyphs::force(Some(false));
        let on = Pal(true);
        assert_eq!(context_bar_cells(0, on), "▱▱▱▱▱▱▱▱▱▱");
        assert_eq!(context_bar_cells(8, on), "▰▱▱▱▱▱▱▱▱▱");
        assert_eq!(context_bar_cells(10, on), "▰▱▱▱▱▱▱▱▱▱");
        assert_eq!(context_bar_cells(11, on), "▰▰▱▱▱▱▱▱▱▱");
        assert_eq!(context_bar_cells(41, on), "▰▰▰▰▰▱▱▱▱▱");
        assert_eq!(context_bar_cells(100, on), "▰▰▰▰▰▰▰▰▰▰");
        assert_eq!(context_bar_cells(130, on), "▰▰▰▰▰▰▰▰▰▰");
        govrun_tui::glyphs::force(Some(true));
        assert_eq!(context_bar_cells(8, on), "[#.........]");
        assert_eq!(context_bar_cells(55, on), "[######....]");
        govrun_tui::glyphs::force(Some(false));
        // No colour (`NO_COLOR`) on a Unicode terminal: the face is ASCII,
        // and so is the bar.
        assert_eq!(context_bar_cells(8, Pal(false)), "[#.........]");
        assert!(
            compact_welcome_face_row(1, REST, Pal(false))
                .to_string()
                .contains(".-----.")
        );
        // Muted under demotion (40%), warning to the soft cap, danger on.
        assert_eq!(govrun_context::DEMOTE_AT_PCT, 40);
        for (pct, band) in [
            (0, "muted"),
            (39, "muted"),
            (40, "warning"),
            (59, "warning"),
            (60, "danger"),
            (95, "danger"),
        ] {
            assert_eq!(context_bar_band(pct, 60), band, "{pct}");
            assert_eq!(context_bar_band(pct, 0), band, "default cap {pct}");
        }
        // A lower soft cap moves the danger band, demotion held under it.
        assert_eq!(context_bar_band(35, 30), "danger");
        assert_eq!(context_bar_band(25, 30), "muted");
        // The window is the picked model's, never a constant.
        let mut s = PaneState::new(info(false));
        for (window, used, want) in [
            (200_000u32, 16_000u64, "context ▰▱▱▱▱▱▱▱▱▱ 8% of 200k"),
            (1_000_000, 80_000, "context ▰▱▱▱▱▱▱▱▱▱ 8% of 1M"),
            (8_192, 4_000, "context ▰▰▰▰▰▱▱▱▱▱ 48% of 8k"),
        ] {
            s.info.window = window;
            s.ctx = Some((used, false));
            let span = context_bar_span(&s, Pal(true)).unwrap();
            assert_eq!(span.content, want);
            let plain = context_bar_span(&s, Pal(false)).unwrap();
            assert!(plain.content.contains("% of "), "{}", plain.content);
        }
        let mut colour = |pct: u64| {
            s.info.window = 100_000;
            s.ctx = Some((pct * 1_000, false));
            context_bar_span(&s, Pal(true)).unwrap().style
        };
        assert_eq!(colour(8), Pal(true).fg(MUTED));
        assert_eq!(colour(45), Pal(true).fg(WARNING));
        assert_eq!(colour(70), Pal(true).fg(DANGER));
    }

    // ---- notices under the status line ----

    #[test]
    fn a_notice_shows_under_the_status_line_for_six_seconds_then_clears() {
        govrun_tui::glyphs::force(Some(false));
        let t0 = Instant::now();
        let mut s = PaneState::new(info(false));
        s.now_override = Some(t0);
        s.notice("copied 81 characters");
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let r = rows(&draw(&s, w, h));
            let (sy, _) = row_with(&r, "claude-sonnet-5 · watch only");
            // Directly under the status line, which sits under the box.
            assert_eq!(r[sy + 1].trim(), "copied 81 characters", "{w}x{h}: {r:#?}");
            assert!(r[sy - 1].contains('╰'), "{w}x{h}: {r:#?}");
            // Never in the transcript.
            assert_eq!(
                r.iter().filter(|l| l.contains("copied 81")).count(),
                1,
                "{w}x{h}: {r:#?}"
            );
        }
        // Still there at 5 s; gone at 6 s.
        s.now_override = Some(t0 + Duration::from_secs(5));
        assert_eq!(s.notice_shown(), Some("copied 81 characters"));
        s.now_override = Some(t0 + Duration::from_secs(6));
        assert_eq!(s.notice_shown(), None);
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let r = rows(&draw(&s, w, h));
            assert!(
                !r.iter().any(|l| l.contains("copied 81")),
                "{w}x{h}: {r:#?}"
            );
        }
        let r = rows(&draw(&s, 120, 40));
        let (sy, _) = row_with(&r, "claude-sonnet-5 · watch only");
        assert_eq!(r[sy + 1].trim(), "", "the row stays, blank, over 24 rows");
        // The next notice takes the row at once.
        s.notice("SecureVector app connected · detection on");
        let r = rows(&draw(&s, 120, 40));
        assert_eq!(
            r[sy + 1].trim(),
            "SecureVector app connected · detection on"
        );
        // The pane's own text is never a notice: the transcript is as it was.
        assert!(s.items.is_empty() || !format!("{:?}", s.items).contains("copied"));
    }

    #[test]
    fn the_notice_row_is_not_drawn_when_empty_at_24_rows() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        // Empty: no row at 24 rows or fewer, a blank row over that.
        assert_eq!(notice_row_text(&s, 76, 24), None);
        assert_eq!(notice_row_text(&s, 56, 20), None);
        assert_eq!(notice_row_text(&s, 116, 25), Some(String::new()));
        assert_eq!(notice_row_text(&s, 116, 40), Some(String::new()));
        // So the small frame is the one without the notice row: the box, the
        // status line, the hints on the last row.
        assert_eq!(
            footer_with_notice(&s, 76, 24, Pal(false)).len(),
            footer_lines(&s, 76, Pal(false)).len()
        );
        let r = rows(&draw(&s, 80, 24));
        assert!(r[21].contains('╰'), "{r:#?}");
        assert!(r[22].contains("claude-sonnet-5 · watch only"), "{r:#?}");
        assert!(r[23].trim_end().ends_with("? keys"), "{r:#?}");
        // A notice showing takes one row there too.
        s.notice("queue: empty · /queue <task> adds one");
        assert_eq!(
            footer_with_notice(&s, 76, 24, Pal(false)).len(),
            footer_lines(&s, 76, Pal(false)).len() + 1
        );
        let r = rows(&draw(&s, 80, 24));
        let (sy, _) = row_with(&r, "claude-sonnet-5 · watch only");
        assert_eq!(r[sy + 1].trim(), "queue: empty · /queue <task> adds one");
        assert!(r[23].trim_end().ends_with("? keys"), "{r:#?}");
    }

    #[test]
    fn the_drawer_notices_section_keeps_the_last_fifty() {
        let mut s = PaneState::new(info(false));
        s.stamp_override = Some("09:41".into());
        // No section until one came.
        assert!(!s.gov_sections().contains(&Sec::Notices));
        for i in 0..60 {
            s.notice(format!("notice {i}"));
        }
        assert_eq!(s.notices.len(), crate::pane::NOTICE_KEEP);
        assert_eq!(crate::pane::NOTICE_KEEP, 50);
        assert_eq!(s.notices.front().unwrap().text, "notice 10");
        assert_eq!(s.notices.back().unwrap().text, "notice 59");
        assert_eq!(s.notices_said, 60);
        assert!(s.gov_sections().contains(&Sec::Notices));
        assert!(s.items.is_empty(), "{:?}", s.items);
        s.gov_open.push(Sec::Notices);
        let d = quiet_drawer(&s, 90);
        let head = d
            .iter()
            .position(|l| l.contains("Notices (50)"))
            .expect("header");
        // The text of each row; the time sits at the right when it fits.
        let rows: Vec<&str> = d[head + 1..]
            .iter()
            .map(|l| l.trim().split("  ").next().unwrap_or(""))
            .collect();
        assert_eq!(rows.len(), 50, "{d:#?}");
        // Newest first; the ten oldest are gone.
        assert_eq!(rows[0], "notice 59");
        assert_eq!(rows[49], "notice 10");
        assert!(!rows.contains(&"notice 9"), "{d:#?}");
        // Each with the time it came.
        let stamped = drawer_lines(&s, 60, 40, Pal(false))
            .0
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|x| x.content.as_ref())
                    .collect::<String>()
            })
            .filter(|l| l.contains("notice 59"))
            .collect::<Vec<_>>();
        assert!(stamped[0].contains("09:41"), "{stamped:?}");
    }

    #[test]
    fn the_status_line_total_includes_sub_agent_spend() {
        // The status line's `$` is the session total: main,
        // summarizer and every subagent.
        govrun_tui::glyphs::force(Some(false));
        let s = strip_team_of(2);
        assert_eq!(s.spend_micro_usd(), 120_000 + 2 * 40_000);
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let r = rows(&draw(&s, w, h));
            assert!(
                r.iter().any(
                    |l| l.contains("recorded · context [#####.....] 45% of 200k · $0.20")
                        || l.contains("recorded · context 45% · $0.20")
                ),
                "{w}x{h}: {r:#?}"
            );
        }
        // The strip's `main` keeps the session agent's own figure.
        assert_eq!(s.own_spend_micro_usd(), 120_000);
    }

    #[test]
    fn cost_shows_main_sub_agents_summarizer_and_total() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = strip_team_of(2);
        s.totals.summarizer_micro_usd = 10_000;
        assert_eq!(
            crate::pane::spend_split_line(&s),
            "main $0.11 · sub-agents $0.08 (2) · summarizer $0.01 · total $0.20"
        );
        // The drawer's Context & Cost lists the same by agent, then the
        // estimate line under the total.
        s.turn = 1;
        s.toggle_sec(Sec::Context);
        let t = drawer_text(&s);
        let words = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
        let at = |w: &str| {
            t.iter()
                .position(|l| words(l) == w)
                .unwrap_or_else(|| panic!("{w:?} not in {t:#?}"))
        };
        let main = at("main $0.11");
        assert_eq!(at("explore-1 $0.04 running"), main + 1);
        assert_eq!(at("review-1 $0.04"), main + 2);
        assert_eq!(at("summarizer $0.01"), main + 3);
        assert_eq!(at("total $0.20"), main + 4);
        assert!(t[main + 5].starts_with("  estimate · vendor bill may differ slightly"));
        // At 120 columns the drawer is narrower: the line wraps whole.
        let r = rows(&draw(
            &{
                let mut d = s.clone();
                d.drawer = true;
                d
            },
            120,
            40,
        ));
        assert!(
            r.iter()
                .any(|l| l.contains("vendor bill may differ slightly")),
            "{r:#?}"
        );
        assert!(r.iter().any(|l| l.contains("/cost explains")), "{r:#?}");
    }

    #[test]
    fn the_drawer_caps_its_sub_agent_rows_and_cost_lists_them_all() {
        govrun_tui::glyphs::force(Some(false));
        let members = (1..=8)
            .map(|i| member(&format!("agent-{i}"), govrun_team::Status::Done))
            .collect();
        let s = teamed(members);
        let capped = crate::pane::spend_breakdown_lines(&s, Some(DRAWER_SPEND_ROWS));
        assert_eq!(capped.len(), 1 + 6 + 3, "{capped:#?}");
        assert_eq!(capped[7], "+2 more · /cost shows all");
        let all = crate::pane::spend_breakdown_lines(&s, None);
        assert_eq!(all.len(), 1 + 8 + 2, "{all:#?}");
    }

    #[test]
    fn the_governance_drawer_is_open_at_start_with_the_g_hides_this_hint() {
        govrun_tui::glyphs::force(Some(false));
        // Wide enough to sit beside the transcript: open, the input keeps
        // the keys, the title says how to hide it.
        let mut s = PaneState::new(info(false));
        s.open_drawer_at_start(120, true);
        assert!(s.drawer && !s.drawer_focus);
        let r = rows(&draw(&s, 120, 40));
        let (_, title) = row_with(&r, "Governance · g hides this");
        assert!(title.contains("watch only"), "{title}");
        // Narrower than the side drawer: closed as before, with its hint.
        let mut narrow = PaneState::new(info(false));
        narrow.open_drawer_at_start(80, true);
        assert!(!narrow.drawer);
        row_with(&rows(&draw(&narrow, 80, 24)), "g shows every call governed");
        // Hidden last time: closed at any width.
        let mut hidden = PaneState::new(info(false));
        hidden.open_drawer_at_start(120, false);
        assert!(!hidden.drawer);
    }

    #[test]
    fn pressing_g_to_close_is_remembered_in_the_user_config_only() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, "# mine\n[ui]\ntheme = \"dark\"\n").unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".govrun")).unwrap();
        let policy = repo.join(".govrun").join("policy.toml");
        std::fs::write(&policy, "[model]\nwindow = 1000\n").unwrap();
        let mut s = PaneState::new(info(false));
        s.open_drawer_at_start(120, true);
        // `g` then a letter in the seed window types `go`: nothing kept.
        s.on_key(key(KeyCode::Char('g')));
        s.on_key(key(KeyCode::Char('o')));
        assert!(s.drawer && s.input == "go");
        assert_eq!(
            s.take_drawer_pref(Instant::now() + crate::pane::G_WORD * 2),
            None
        );
        s.input.clear();
        // `g` alone closes it; once the `g` stands it is to be remembered.
        s.on_key(key(KeyCode::Char('g')));
        assert!(!s.drawer);
        assert_eq!(s.take_drawer_pref(Instant::now()), None, "not yet");
        let pref = s.take_drawer_pref(Instant::now() + crate::pane::G_WORD * 2);
        assert_eq!(pref, Some(false));
        crate::remember_governance(&user, false).unwrap();
        let text = std::fs::read_to_string(&user).unwrap();
        assert!(text.starts_with("# mine"), "{text}");
        assert!(text.contains("theme = \"dark\""), "{text}");
        assert!(text.contains("governance = \"closed\""), "{text}");
        assert_eq!(
            std::fs::read_to_string(&policy).unwrap(),
            "[model]\nwindow = 1000\n",
            "the repository's policy is never written"
        );
        // The next session starts closed; `g` opens it and that is kept.
        let open = govrun_core::config::governance_setting(Some(&user)).unwrap();
        assert!(!open);
        let mut next = PaneState::new(info(false));
        next.open_drawer_at_start(120, open);
        assert!(!next.drawer);
        next.on_key(key(KeyCode::Char('g')));
        assert_eq!(
            next.take_drawer_pref(Instant::now() + crate::pane::G_WORD * 2),
            Some(true)
        );
        crate::remember_governance(&user, true).unwrap();
        assert!(govrun_core::config::governance_setting(Some(&user)).unwrap());
    }

    #[test]
    fn typing_works_at_start_with_the_drawer_open() {
        govrun_tui::glyphs::force(Some(false));
        let mut s = PaneState::new(info(false));
        s.open_drawer_at_start(120, true);
        for c in "fix the parser".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(s.input, "fix the parser");
        assert!(s.drawer && !s.drawer_focus, "the input keeps the keys");
        let r = rows(&draw(&s, 120, 40));
        row_with(&r, "Enter send   Tab drawer   g close");
        row_with(&r, "Governance · g hides this");
        // The welcome's `g shows …` hint goes while the drawer is open.
        assert!(
            !r.iter().any(|l| l.contains("g shows every call governed")),
            "{r:#?}"
        );
    }
}
