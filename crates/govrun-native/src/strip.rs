//! The agents strip: one row under the input box while this
//! session has a team. `agents`, then each agent, `main` first, as a small
//! Guardian: the Warden's 5-column face for its state (the same grammar
//! as the status line), its name, its tokens in and out and its starred
//! cost (`$0.04*`, the star is [`govrun_tui::brand::COST_ESTIMATE_NOTE`]).
//!
//! `agents   ◉_◉ main   ◌_◌ tests   ✕_✕ docs`: a running child thinks,
//! one waiting on an ask asks, a failed one is blocked, a finished one
//! smiles for two seconds and then rests. How full each context is lives
//! in the drawer.

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use govrun_mascot::{ColorMode, WardenState};
use govrun_team::Status;

use crate::pane::{MUTED, Pal, PaneState, SECONDARY, TEXT};

/// App ticks (12 a second) per face frame while only the strip moves: the
/// working scan's and the thinking pulse's step.
pub const FACE_EVERY: u32 = 6;
/// The strip's label.
pub const LABEL: &str = "agents";
/// Between two agents (each face carries a space either side).
pub const SEP: &str = "  ";
/// The orchestrator's name on the strip.
pub const MAIN_NAME: &str = "main";

/// The face a child shows for its status: running thinks, waiting asks, a
/// failure or a spent budget is blocked, done smiles while `fresh` (its
/// first two seconds) and then rests, queued and stopped rest.
pub fn face_of(status: Status, fresh: bool) -> WardenState {
    match status {
        Status::Running => WardenState::Waiting,
        Status::Waiting => WardenState::Ask,
        Status::Failed | Status::OverBudget => WardenState::Blocked,
        Status::Done if fresh => WardenState::Done,
        Status::Done | Status::Queued | Status::Stopped => WardenState::Idle,
    }
}

/// One agent on the strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripAgent {
    pub name: String,
    pub status: Status,
    /// The face it shows.
    pub face: WardenState,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_micro_usd: u64,
    pub context_tokens: u64,
    pub context_window: u32,
    /// The model's prices are known: without them there is no cost field
    /// (never a `$0.00*` that is not one).
    pub priced: bool,
    /// The model is priced and every price is zero: the cost field reads
    /// `free` while nothing has been spent.
    pub free: bool,
}

impl StripAgent {
    /// A team member as the strip shows it.
    pub fn of_member(m: &govrun_team::Member) -> StripAgent {
        let fresh = m
            .finished
            .is_some_and(|t| t.elapsed().is_ok_and(|e| e < crate::pane::REACT_DONE));
        StripAgent {
            name: crate::pane::shown(&m.name),
            status: m.status,
            face: face_of(m.status, fresh),
            tokens_in: m.tokens_in,
            tokens_out: m.tokens_out,
            cost_micro_usd: m.cost_micro_usd,
            context_tokens: m.context_tokens,
            context_window: m.context_window,
            priced: m.cost_micro_usd > 0 || listed(&m.model),
            // A member carries only its model id, and the bundled catalog
            // has no free entry: `free` is the main agent's alone.
            free: false,
        }
    }

    /// Settled: done, stopped or queued (the first left out when space
    /// is short).
    pub fn settled(&self) -> bool {
        matches!(self.status, Status::Done | Status::Stopped | Status::Queued)
    }
}

/// `model` has a price in the bundled catalog (kept once: the strip asks
/// on every frame).
fn listed(model: &str) -> bool {
    static CATALOG: std::sync::OnceLock<govrun_provider::Catalog> = std::sync::OnceLock::new();
    CATALOG
        .get_or_init(govrun_provider::Catalog::bundled)
        .get(model)
        .is_some()
}

/// The agents the strip shows: `main` (this session's own agent, from the
/// counters the status line and `/cost` read), then the team's members in
/// start order. Empty without a team or before its first member.
pub fn agents(s: &PaneState) -> Vec<StripAgent> {
    let Some(team) = &s.team else {
        return Vec::new();
    };
    let mut members = team.0.members();
    if members.is_empty() {
        return Vec::new();
    }
    members.sort_by_key(|m| m.started);
    let status = if s.ask.is_some() {
        Status::Waiting
    } else if s.running {
        Status::Running
    } else {
        Status::Done
    };
    let st = &s.status;
    let main = StripAgent {
        name: MAIN_NAME.to_string(),
        status,
        // The status line's own face.
        face: s.warden().0,
        tokens_in: s.input_tokens
            + st.input_tokens
            + s.cache_read_tokens
            + st.cache_read_tokens
            + s.cache_write_tokens
            + st.cache_write_tokens,
        tokens_out: s.output_tokens + st.output_tokens,
        // The session's own calls: each member's spend is its own row.
        cost_micro_usd: s.own_spend_micro_usd(),
        context_tokens: s.ctx.map_or(0, |c| c.0),
        context_window: s.info.window,
        priced: s.totals.priced,
        free: s.totals.free,
    };
    std::iter::once(main)
        .chain(members.iter().map(StripAgent::of_member))
        .collect()
}

/// `980`, `12.4k`, `124k`, `1.2M`.
pub fn tokens_short(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 99_950 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else if n < 999_500 {
        format!("{}k", (n + 500) / 1_000)
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

/// `$0.04*`, `<$0.01*` under a cent, `$0.00*` for nothing.
pub fn cost_starred(micro_usd: u64) -> String {
    if micro_usd > 0 && micro_usd < 10_000 {
        "<$0.01*".to_string()
    } else {
        format!("${:.2}*", micro_usd as f64 / 1_000_000.0)
    }
}

/// What a segment carries at one step of the width rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    cost: bool,
    tokens: bool,
    name_max: Option<usize>,
}

/// The width rule, in order: everything, no cost, no tokens, names cut
/// to 8, names cut to 4 (then as many agents as fit and `+n`).
const SHAPES: [Shape; 5] = [
    Shape {
        cost: true,
        tokens: true,
        name_max: None,
    },
    Shape {
        cost: false,
        tokens: true,
        name_max: None,
    },
    Shape {
        cost: false,
        tokens: false,
        name_max: None,
    },
    Shape {
        cost: false,
        tokens: false,
        name_max: Some(8),
    },
    Shape {
        cost: false,
        tokens: false,
        name_max: Some(4),
    },
];

fn cut(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > max {
            break;
        }
        out.push(c);
        w += cw;
    }
    out
}

/// The face's five cells: the Warden's strip at `tick` in `mode`.
fn face_spans(state: WardenState, tick: u32, mode: ColorMode) -> Vec<Span<'static>> {
    let frame = govrun_mascot::strip(state, govrun_tui::warden_tick(state, tick), mode);
    crate::pane::ansi_spans(frame.rows.first().map(String::as_str).unwrap_or(""))
}

fn segment(a: &StripAgent, shape: Shape, tick: u32, p: Pal, mode: ColorMode) -> Vec<Span<'static>> {
    let mut out = face_spans(a.face, tick, mode);
    let name = match shape.name_max {
        Some(n) => cut(&a.name, n),
        None => a.name.clone(),
    };
    let name_style = if a.name == MAIN_NAME {
        p.bold(TEXT)
    } else {
        p.fg(SECONDARY)
    };
    out.push(Span::styled(name, name_style));
    if shape.tokens {
        out.push(Span::styled(
            format!(
                " {}↓ {}↑",
                tokens_short(a.tokens_in),
                tokens_short(a.tokens_out)
            ),
            p.fg(MUTED),
        ));
    }
    if shape.cost && a.priced {
        let cost = if a.free && a.cost_micro_usd == 0 {
            "free".to_string()
        } else {
            cost_starred(a.cost_micro_usd)
        };
        out.push(Span::styled(format!(" {cost}"), p.fg(MUTED)));
    }
    out
}

fn width_of(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.width()).sum()
}

fn join(segs: Vec<Vec<Span<'static>>>, label: bool, p: Pal) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    if label {
        out.push(Span::styled(LABEL, p.fg(MUTED)));
        out.push(Span::raw(SEP));
    }
    for (i, seg) in segs.into_iter().enumerate() {
        if i > 0 {
            out.push(Span::raw(SEP));
        }
        out.extend(seg);
    }
    out
}

/// The strip for `agents` in `width` columns at animator tick `tick`, the
/// faces in `mode`, never wider and never wrapped (see [`SHAPES`] for what
/// goes first). When even the narrowest shape does not fit, the label and
/// the settled agents go, then the first agents that fit and `+n`.
pub fn strip_spans(
    agents: &[StripAgent],
    width: usize,
    tick: u32,
    p: Pal,
    mode: ColorMode,
) -> Vec<Span<'static>> {
    if agents.is_empty() {
        return Vec::new();
    }
    let label_w = LABEL.width() + SEP.width();
    for shape in SHAPES {
        let segs: Vec<_> = agents
            .iter()
            .map(|a| segment(a, shape, tick, p, mode))
            .collect();
        let total: usize = label_w
            + segs.iter().map(|s| width_of(s)).sum::<usize>()
            + SEP.width() * (agents.len() - 1);
        if total <= width {
            return join(segs, true, p);
        }
    }
    // Space is short: `main` and the agents still moving, the first that
    // fit, then `+n` for the rest.
    let last = SHAPES[SHAPES.len() - 1];
    let shown_first: Vec<&StripAgent> = agents
        .iter()
        .enumerate()
        .filter(|(i, a)| *i == 0 || !a.settled())
        .map(|(_, a)| a)
        .collect();
    let segs: Vec<_> = shown_first
        .iter()
        .map(|a| segment(a, last, tick, p, mode))
        .collect();
    let mut used = 0;
    let mut shown = 0;
    for (i, seg) in segs.iter().enumerate() {
        let rest = agents.len() - i - 1;
        let more = if rest > 0 {
            format!("  +{rest}").width()
        } else {
            0
        };
        let sep = if i > 0 { SEP.width() } else { 0 };
        if used + sep + width_of(seg) + more > width {
            break;
        }
        used += sep + width_of(seg);
        shown += 1;
    }
    let rest = agents.len() - shown;
    let mut out = join(segs.into_iter().take(shown).collect(), false, p);
    if rest > 0 {
        let more = if shown > 0 {
            format!("  +{rest}")
        } else {
            format!("+{rest}")
        };
        if used + more.width() <= width {
            out.push(Span::styled(more, p.fg(MUTED)));
        } else if width > 0 {
            // Not even the count fits: one `…` says agents are hidden.
            out.push(Span::styled(govrun_tui::glyph("…", "~"), p.fg(MUTED)));
        }
    }
    out
}

/// The strip's line for the pane, `None` without a team.
pub fn strip_line(s: &PaneState, width: usize, p: Pal) -> Option<Line<'static>> {
    let agents = agents(s);
    if agents.is_empty() {
        return None;
    }
    let moving = s.info.animate && !s.reduced_motion;
    let tick = if moving { s.wait_tick } else { 0 };
    let mode = if p.0 && !govrun_tui::ascii_terminal() {
        s.info.mascot_mode
    } else {
        ColorMode::None
    };
    Some(Line::from(strip_spans(&agents, width, tick, p, mode)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str, status: Status) -> StripAgent {
        StripAgent {
            name: name.to_string(),
            status,
            face: face_of(status, false),
            tokens_in: 12_400,
            tokens_out: 980,
            cost_micro_usd: 40_000,
            context_tokens: 0,
            context_window: 200_000,
            priced: true,
            free: false,
        }
    }

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    const TRUE: ColorMode = ColorMode::TrueColor;
    const PLAIN: ColorMode = ColorMode::None;

    #[test]
    fn each_child_is_a_guardian_with_its_state() {
        assert_eq!(face_of(Status::Running, false), WardenState::Waiting);
        assert_eq!(face_of(Status::Waiting, false), WardenState::Ask);
        assert_eq!(face_of(Status::Failed, false), WardenState::Blocked);
        assert_eq!(face_of(Status::OverBudget, false), WardenState::Blocked);
        assert_eq!(face_of(Status::Done, true), WardenState::Done);
        assert_eq!(face_of(Status::Done, false), WardenState::Idle);
        assert_eq!(face_of(Status::Queued, false), WardenState::Idle);
        assert_eq!(face_of(Status::Stopped, false), WardenState::Idle);
        let mut main = agent(MAIN_NAME, Status::Done);
        main.face = WardenState::Idle;
        let three = [
            main,
            agent("review", Status::Waiting),
            agent("tests", Status::Running),
            agent("docs", Status::Failed),
        ];
        let row = text(&strip_spans(&three, 53, 0, Pal(true), TRUE));
        assert_eq!(row, "agents   ◉_◉ main   ◉?◉ review   ◌_◌ tests   ✕_✕ docs");
        // One face per child, each in its state's colour.
        let spans = strip_spans(&three, 53, 0, Pal(true), TRUE);
        let fg = |face: &str| {
            spans
                .iter()
                .find(|s| s.content == face)
                .and_then(|s| s.style.fg)
        };
        assert_ne!(fg(" ✕_✕ "), fg(" ◉?◉ "));
        assert_ne!(fg(" ◌_◌ "), fg(" ✕_✕ "));
        // Without colour the ASCII twins tell them apart.
        let plain = text(&strip_spans(&three, 53, 0, Pal(false), PLAIN));
        assert_eq!(
            plain,
            "agents   o_o main   o?o review   ._. tests   x_x docs"
        );
    }

    #[test]
    fn a_running_child_moves_and_a_settled_one_holds_still() {
        let tests = agent("tests", Status::Running);
        let done = agent("done", Status::Done);
        let at = |a: &StripAgent, t| {
            text(&strip_spans(
                std::slice::from_ref(a),
                80,
                t,
                Pal(true),
                TRUE,
            ))
        };
        // Thinking pulses its grey; the glyphs stay.
        let a = strip_spans(std::slice::from_ref(&tests), 80, 0, Pal(true), TRUE);
        let b = strip_spans(
            std::slice::from_ref(&tests),
            80,
            FACE_EVERY,
            Pal(true),
            TRUE,
        );
        assert_eq!(text(&a), text(&b));
        assert_ne!(a, b);
        assert_eq!(at(&done, 0), at(&done, FACE_EVERY));
    }

    #[test]
    fn tokens_and_the_starred_cost_read_short() {
        assert_eq!(tokens_short(980), "980");
        assert_eq!(tokens_short(12_400), "12.4k");
        assert_eq!(tokens_short(124_000), "124k");
        assert_eq!(tokens_short(1_200_000), "1.2M");
        assert_eq!(cost_starred(40_000), "$0.04*");
        assert_eq!(cost_starred(3_000), "<$0.01*");
        assert_eq!(cost_starred(0), "$0.00*");
    }

    #[test]
    fn the_agents_strip_fits_the_width_in_order() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let four = [
            agent(MAIN_NAME, Status::Running),
            agent("explore-1", Status::Running),
            agent("review-1", Status::Waiting),
            agent("test-2", Status::Done),
        ];
        let at = |w: usize| text(&strip_spans(&four, w, 0, Pal(false), PLAIN));
        assert_eq!(
            at(200),
            "agents   ._. main 12.4k↓ 980↑ $0.04*   ._. explore-1 12.4k↓ 980↑ $0.04*   \
             o?o review-1 12.4k↓ 980↑ $0.04*   o_o test-2 12.4k↓ 980↑ $0.04*"
        );
        for w in [116, 76, 56, 20] {
            let row = at(w);
            assert!(row.width() <= w, "{w}: {row}");
        }
        // The cost goes first, the tokens stay.
        assert_eq!(
            at(116),
            "agents   ._. main 12.4k↓ 980↑   ._. explore-1 12.4k↓ 980↑   \
             o?o review-1 12.4k↓ 980↑   o_o test-2 12.4k↓ 980↑"
        );
        // Then the tokens.
        assert_eq!(
            at(76),
            "agents   ._. main   ._. explore-1   o?o review-1   o_o test-2"
        );
        // Then names cut to eight, then to four.
        assert_eq!(
            at(60),
            "agents   ._. main   ._. explore-   o?o review-1   o_o test-2"
        );
        assert_eq!(at(50), "agents   ._. main   ._. expl   o?o revi   o_o test");
        // Narrower still: no label, the settled agents go first, then the
        // first that fit and `+n`, never wider.
        assert_eq!(at(46), " ._. main   ._. expl   o?o revi  +1");
        assert_eq!(at(20), " ._. main  +3");
        assert_eq!(at(4), "+4");
        assert_eq!(at(1), "…");
        assert_eq!(at(0), "");
    }

    #[test]
    fn a_free_model_reads_free_not_zero_dollars() {
        let mut free = agent("local-1", Status::Done);
        free.free = true;
        free.cost_micro_usd = 0;
        let mut idle = agent("idle", Status::Done);
        idle.cost_micro_usd = 0;
        let row = text(&strip_spans(&[free, idle], 200, 0, Pal(false), PLAIN));
        assert_eq!(
            row,
            "agents   o_o local-1 12.4k↓ 980↑ free   o_o idle 12.4k↓ 980↑ $0.00*"
        );
    }

    #[test]
    fn an_unpriced_model_shows_no_cost() {
        let mut free = agent("local-1", Status::Done);
        free.priced = false;
        free.cost_micro_usd = 0;
        let row = text(&strip_spans(
            &[agent(MAIN_NAME, Status::Done), free],
            200,
            0,
            Pal(false),
            PLAIN,
        ));
        assert_eq!(
            row,
            "agents   o_o main 12.4k↓ 980↑ $0.04*   o_o local-1 12.4k↓ 980↑"
        );
    }
}
