//! Drawing the view, laid out like the desktop app's Agent Terminals page:
//! a header bar, a rail of task cards, tiled engine panes, the governance
//! block and the watch table. Colours come from [`crate::theme`]: the
//! app's palette, engine identity colours, and security state in its own
//! colours (deny red, ask amber, allow green, flags by severity).

use chrono::Local;
use govrun_core::{Event, EventKind, Severity, VerdictKind};
use govrun_tui::sanitize;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use uuid::Uuid;

use crate::app::{App, InspectorTab};
use crate::hit::{FooterKey, HitMap, Target};
use crate::layout::{self, ViewLayout};
use crate::model::{
    TaskState, ViewTask, enforcement_word, governance_text, spend_text, state_word,
};
use crate::owned::{StopState, lock};
use crate::theme::{self, Palette};

/// How far back from a cut [`fit`] looks for a word boundary.
const WORD_CUT_REACH: usize = 12;

/// Sanitizes `s` and cuts it to `width` display columns, ending in `…`
/// when cut. The cut falls on a word boundary when one lies within the
/// last [`WORD_CUT_REACH`] cells, so a sentence never ends mid-word; a
/// single token (a model id, a path) is cut where it must be. Never wraps.
pub fn fit(s: &str, width: usize) -> String {
    let s = sanitize(s);
    if s.width() <= width {
        return s;
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    let mut next = None;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            next = Some(c);
            break;
        }
        used += w;
        out.push(c);
    }
    // Cut inside a word: back up to the space before it when near.
    if next != Some(' ')
        && !out.ends_with(' ')
        && let Some(i) = out.rfind(' ')
        && out[i..].width() <= WORD_CUT_REACH
        && !out[..i].trim_end().is_empty()
    {
        out.truncate(i);
    }
    let mut out = out.trim_end().to_string();
    out.push_str(govrun_tui::glyph("…", "~"));
    out
}

/// Wraps `text` on spaces into rows of at most `width` columns; a word
/// wider than `width` is cut with `…`.
pub fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    for word in sanitize(text).split_whitespace() {
        let next = if row.is_empty() {
            word.to_string()
        } else {
            format!("{row} {word}")
        };
        if next.width() <= width {
            row = next;
        } else {
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
            }
            row = fit(word, width);
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// Trims a line's spans to `width` columns.
fn clip_spans(spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let mut out = Vec::new();
    let mut left = width;
    for s in spans {
        if left == 0 {
            break;
        }
        let w = s.content.width();
        if w <= left {
            left -= w;
            out.push(s);
        } else {
            out.push(Span::styled(fit(&s.content, left), s.style));
            left = 0;
        }
    }
    Line::from(out)
}

/// Trims a line's spans to `width` columns like [`clip_spans`], but a
/// span of several words is cut after its last whole word (ellipsis at the
/// end); a single token, such as a path or a model id, is shortened.
fn clip_words(spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let mut out = Vec::new();
    let mut left = width;
    for s in spans {
        if left == 0 {
            break;
        }
        let w = s.content.width();
        if w <= left {
            left -= w;
            out.push(s);
            continue;
        }
        let text = s.content.to_string();
        let lead = text.len() - text.trim_start().len();
        if text.trim().contains(' ') {
            let mut cut = String::new();
            for word in text.trim_start().split(' ') {
                let next = if cut.is_empty() {
                    word.to_string()
                } else {
                    format!("{cut} {word}")
                };
                if lead + next.width() + 1 > left {
                    break;
                }
                cut = next;
            }
            if !cut.is_empty() {
                out.push(Span::styled(
                    format!("{}{cut}{}", &text[..lead], govrun_tui::glyph("…", "~")),
                    s.style,
                ));
                break;
            }
        }
        out.push(Span::styled(fit(&text, left), s.style));
        break;
    }
    Line::from(out)
}

/// Pads a line with spaces (in `style`) out to `width` columns, so a
/// background colour covers the whole row.
fn pad_line(mut line: Line<'static>, width: usize, style: Style) -> Line<'static> {
    let w = line.width();
    if w < width {
        line.spans.push(Span::styled(" ".repeat(width - w), style));
    }
    for s in &mut line.spans {
        s.style = style.patch(s.style);
    }
    line
}

/// Joins `parts` with ` · `, dropping parts from the end of `droppable`
/// (an index list, first dropped first) until the result fits `width`,
/// then cutting the last part on a word boundary. Never cuts mid-word
/// unless a single part is wider than `width`.
pub fn fit_parts(
    parts: &[(String, Style)],
    droppable: &[usize],
    width: usize,
) -> Vec<Span<'static>> {
    let mut keep: Vec<bool> = vec![true; parts.len()];
    let total = |keep: &[bool]| {
        let mut w = 0;
        let mut first = true;
        for (i, (text, _)) in parts.iter().enumerate() {
            if !keep[i] {
                continue;
            }
            if !first {
                w += 3;
            }
            first = false;
            w += text.width();
        }
        w
    };
    for &d in droppable {
        if total(&keep) <= width {
            break;
        }
        if d < keep.len() {
            keep[d] = false;
        }
    }
    let mut spans = Vec::new();
    let mut used = 0;
    let sep = Style::default();
    for (i, (text, style)) in parts.iter().enumerate() {
        if !keep[i] {
            continue;
        }
        let sep_w = if spans.is_empty() { 0 } else { 3 };
        let text = sanitize(text);
        if used + sep_w + text.width() <= width {
            if sep_w > 0 {
                spans.push(Span::styled(" · ".to_string(), sep));
            }
            used += sep_w + text.width();
            spans.push(Span::styled(text, *style));
            continue;
        }
        // Cut on a word boundary, ellipsis at the end.
        let room = width.saturating_sub(used + sep_w + 1);
        if room == 0 {
            break;
        }
        let mut cut = String::new();
        for word in text.split(' ') {
            let next = if cut.is_empty() {
                word.to_string()
            } else {
                format!("{cut} {word}")
            };
            if next.width() > room {
                break;
            }
            cut = next;
        }
        if cut.is_empty() {
            if spans.is_empty() {
                spans.push(Span::styled(fit(&text, width), *style));
            }
            break;
        }
        if sep_w > 0 {
            spans.push(Span::styled(" · ".to_string(), sep));
        }
        spans.push(Span::styled(
            format!("{cut}{}", govrun_tui::glyph("…", "~")),
            *style,
        ));
        break;
    }
    spans
}

fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Low => "low",
        Severity::Medium => "medium",
        Severity::High => "high",
        Severity::Critical => "critical",
    }
}

/// The state glyphs and their colours, one set for the rail, the tab
/// strip and the pane title: (state word, glyph, tone). Each glyph's
/// shape carries its meaning (`waiting` is `◔`, never the `●` of
/// `active`); the tones are the theme's accent, grey and the warning
/// colour only.
pub const STATE_GLYPHS: &[(&str, &str, GlyphTone)] = &[
    ("active", "●", GlyphTone::Accent),
    ("idle", "◐", GlyphTone::Muted),
    ("waiting for you", WAITING_GLYPH, GlyphTone::Warning),
    ("stopped by you", "■", GlyphTone::Muted),
    ("completed", "✓", GlyphTone::Accent),
    ("failed", "✗", GlyphTone::Error),
    ("interrupted", "✗", GlyphTone::Warning),
    ("orphaned", "○", GlyphTone::Warning),
];

/// The `waiting for you` glyph: its own shape, so it never reads as
/// `active` whatever the colours.
pub const WAITING_GLYPH: &str = "◔";

/// A state glyph's colour: the accent for state, grey for the quiet ones,
/// the warning colour for what needs a look (bold for a failure).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphTone {
    Accent,
    Muted,
    Warning,
    Error,
}

impl GlyphTone {
    pub fn style(self, p: Palette) -> Style {
        match self {
            GlyphTone::Accent => p.accent(),
            GlyphTone::Muted => p.muted(),
            GlyphTone::Warning => p.ask(),
            GlyphTone::Error => p.deny(),
        }
    }
}

/// The glyph and tone of a state word (see [`STATE_GLYPHS`]).
pub fn glyph_of(word: &str) -> (&'static str, GlyphTone) {
    let (g, t) = STATE_GLYPHS
        .iter()
        .find(|(w, _, _)| *w == word)
        .map_or(("●", GlyphTone::Muted), |(_, g, t)| (*g, *t));
    (state_plain(g), t)
}

/// The Egress section with no destination rows: true for every engine
/// (an outside engine's fetches may never reach the audit rows).
pub const EGRESS_NONE: &str = "none recorded";

/// A state glyph, plain in an ASCII terminal (`GOVRUN_GLYPHS=ascii`).
pub fn state_plain(g: &'static str) -> &'static str {
    match g {
        "●" => govrun_tui::glyph(g, "*"),
        "◐" => govrun_tui::glyph(g, "."),
        WAITING_GLYPH => govrun_tui::glyph(g, "?"),
        "■" => govrun_tui::glyph(g, "#"),
        "✓" => govrun_tui::glyph(g, "+"),
        "✗" => govrun_tui::glyph(g, "x"),
        "○" | "◦" => govrun_tui::glyph(g, "o"),
        "⚑" => govrun_tui::glyph(g, "!"),
        _ => g,
    }
}

/// [`SELECTED_MARKER`], `>` in an ASCII terminal.
pub fn selected_marker() -> &'static str {
    govrun_tui::glyph(SELECTED_MARKER, ">")
}

/// The state glyph for an agent, from its state word.
pub fn glyph(t: &ViewTask) -> &'static str {
    glyph_of(&state_word(t)).0
}

/// The state glyph as drawn in palette `p`: the same shape with or
/// without colour.
pub fn glyph_in(t: &ViewTask, _p: Palette) -> &'static str {
    glyph(t)
}

/// The colour of an agent's state glyph; a stop that failed is red.
pub fn glyph_style(t: &ViewTask, p: Palette) -> Style {
    let stop = t.owned.as_ref().map(|o| o.stop_state());
    if t.is_live() && stop == Some(StopState::Failed) {
        return p.deny();
    }
    glyph_of(&state_word(t)).1.style(p)
}

/// The state glyph as a span.
/// The waiting indicator's clock for one frame: the app tick, how the dots
/// are drawn, and the time the elapsed seconds count to.
#[derive(Debug, Clone, Copy)]
pub struct Wait {
    pub tick: u32,
    pub style: govrun_tui::WaitStyle,
    pub now: chrono::DateTime<chrono::Utc>,
}

impl Wait {
    /// Frame 0, still, now: tests and callers without a clock.
    pub fn still(p: Palette) -> Wait {
        Wait {
            tick: 0,
            style: govrun_tui::WaitStyle {
                color: p.color(),
                ascii: govrun_tui::waiting::ascii_terminal(),
                still: true,
            },
            now: chrono::Utc::now(),
        }
    }

    fn elapsed(&self, since: chrono::DateTime<chrono::Utc>) -> Option<std::time::Duration> {
        (self.now - since).to_std().ok()
    }
}

/// A call in flight: its tool, its subject, when it began.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flight {
    pub tool: String,
    pub subject: String,
    pub since: chrono::DateTime<chrono::Utc>,
}

/// What a live task has in flight, from its audit: whether a model call is
/// out (its `model_call_started` has no answer yet, with when it began),
/// and the tool calls running, oldest first. Calls pair with their finish
/// by tool, oldest first (the audit's own pairing), so parallel calls stay
/// apart; a call waiting on an ask is not in flight until it is allowed.
/// A stop, a finish or a new start ends everything.
pub fn flights(t: &ViewTask) -> (Option<chrono::DateTime<chrono::Utc>>, Vec<Flight>) {
    // Read once per change of the audit: the key is the event count, the
    // last event's id and whether the task is live.
    let key = (t.events.len(), t.events.last().map(|e| e.id), t.is_live());
    let mut cache = crate::owned::lock(&t.flights_cache);
    if let Some((k, v)) = cache.as_ref()
        && *k == key
    {
        return v.clone();
    }
    let v = scan_flights(t);
    *cache = Some((key, v.clone()));
    v
}

fn scan_flights(t: &ViewTask) -> (Option<chrono::DateTime<chrono::Utc>>, Vec<Flight>) {
    if !t.is_live() {
        return (None, Vec::new());
    }
    // (call, asking)
    let mut open: Vec<(Flight, bool)> = Vec::new();
    let mut thinking = None;
    let close = |open: &mut Vec<(Flight, bool)>, tool: &str| {
        if let Some(i) = open.iter().position(|(f, _)| f.tool == tool) {
            open.remove(i);
        }
    };
    // Only what follows the last event that ends everything matters: the
    // scan starts there, found from the tail.
    let from = t
        .events
        .iter()
        .rposition(|e| {
            matches!(
                e.kind,
                EventKind::Interrupted { .. }
                    | EventKind::TaskFinished { .. }
                    | EventKind::TaskStarted { .. }
            )
        })
        .map_or(0, |i| i + 1);
    // The gate writes the answer's own verdict right after `ask_resolved`;
    // that verdict is the answer, not another call's.
    let mut answered: Option<String> = None;
    for e in &t.events[from..] {
        if let EventKind::Verdict { tool, .. } = &e.kind
            && answered.as_deref() == Some(tool.as_str())
        {
            answered = None;
            continue;
        }
        answered = None;
        match &e.kind {
            EventKind::ModelCallStarted { .. } => thinking = Some(e.at),
            EventKind::ModelCall { .. } | EventKind::ContextUsage { .. } => thinking = None,
            EventKind::ToolCallStarted {
                tool,
                summary,
                subject,
            } => {
                let sub = if subject.is_empty() { summary } else { subject };
                let sub = sub.strip_prefix(&format!("{tool} · ")).unwrap_or(sub);
                open.push((
                    Flight {
                        tool: tool.clone(),
                        subject: sub.to_string(),
                        since: e.at,
                    },
                    false,
                ));
            }
            // The `ask` row parks the call (its `ask` verdict comes just
            // before it for the same call, so it is not a second one).
            // The newest open call of the tool: the ask follows its own
            // start.
            EventKind::Ask { tool, .. } => {
                if let Some(c) = open.iter_mut().rev().find(|(f, a)| f.tool == *tool && !a) {
                    c.1 = true;
                }
            }
            // Auto-approve answered an ask no `ask` row parked: another
            // call's real pending ask stays open.
            EventKind::AskResolved { answer, .. } if answer == crate::model::AUTO_RULE => {}
            EventKind::AskResolved { answer, .. } => {
                if let Some(i) = open.iter().position(|(_, a)| *a) {
                    answered = Some(open[i].0.tool.clone());
                    if answer == "allow" {
                        open[i].1 = false;
                        open[i].0.since = e.at;
                    } else {
                        open.remove(i);
                    }
                }
            }
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Deny,
                ..
            }
            | EventKind::ToolCall { tool, .. } => close(&mut open, tool),
            _ => {}
        }
    }
    let running = open
        .into_iter()
        .filter(|(_, asking)| !asking)
        .map(|(f, _)| f)
        .collect();
    (thinking, running)
}

/// What a live task is waiting on, for the rail: `thinking` while a model
/// call is out, else `<tool> · <subject>` of the newest running call, with
/// when it began. `None` when nothing is in flight.
pub fn in_flight(t: &ViewTask) -> Option<(String, chrono::DateTime<chrono::Utc>)> {
    let (thinking, running) = flights(t);
    if let Some(at) = thinking {
        return Some(("thinking".into(), at));
    }
    running.last().map(|f| {
        let word = if f.subject.is_empty() {
            f.tool.clone()
        } else {
            format!("{} · {}", f.tool, f.subject)
        };
        (word, f.since)
    })
}

fn glyph_span(t: &ViewTask, p: Palette) -> Span<'static> {
    Span::styled(glyph_in(t, p).to_string(), glyph_style(t, p))
}

/// The style for a state word.
pub fn state_style(t: &ViewTask, word: &str, p: Palette) -> Style {
    let stop = t.owned.as_ref().map(|o| o.stop_state());
    if t.is_live() && stop == Some(StopState::Failed) {
        return p.deny();
    }
    match word {
        "active" => p.accent(),
        "failed" => p.deny(),
        "waiting for you" => p.ask(),
        "interrupted" | "orphaned" => p.warning(),
        "stopped by you" => p.secondary(),
        _ => p.muted(),
    }
}

/// The one state word a tile shows, in its title and its foot alike (and
/// in the narrow summary line): [`live_word`]. Never shortened, so a
/// redraw or a resize never changes it.
pub fn tile_state_word(t: &ViewTask) -> String {
    if in_setup(t) {
        return SETUP_WORD.to_string();
    }
    live_word(t)
}

/// The tile word while the harness's setup card is up: nothing has run,
/// so the title reads `repo · govrun · setup` (no model) and the header
/// counts no running agent.
pub const SETUP_WORD: &str = "setup";

/// True while a setup launch is still on its card: the harness has not
/// recorded a task (no model yet).
pub fn in_setup(t: &ViewTask) -> bool {
    t.setup && t.model.trim().is_empty() && t.is_live()
}

/// The state word with the stop progress folded in.
fn live_word(t: &ViewTask) -> String {
    let stop = t.owned.as_ref().map(|o| o.stop_state());
    if t.is_live() {
        if stop == Some(StopState::Failed) {
            return "stop failed".to_string();
        }
        if stop == Some(StopState::Stopping) {
            return govrun_tui::glyph("stopping…", "stopping...").to_string();
        }
    }
    state_word(t)
}

/// The zone word: `enforced` or `observed`, secondary, as
/// plain text; the word is never shortened.
pub fn zone_chip(enforce: &str, p: Palette) -> Span<'static> {
    Span::styled(
        govrun_tui::mode_display(enforce),
        p.pill(theme::TEXT_SECONDARY),
    )
}

fn enforcement_style(word: &str, p: Palette) -> Style {
    match word {
        "enforced" => p.accent(),
        _ => p.muted(),
    }
}

/// Elapsed time as `mm:ss` or `h:mm:ss`: from the task's start until now
/// while it runs, frozen at its final duration once it ended. `–` when the
/// end was never recorded (an orphaned or cut-off record) or the start is
/// unknown, never a made-up `00:00`.
fn elapsed_text(t: &ViewTask) -> String {
    let end = match t.state {
        TaskState::Running { .. } | TaskState::Idle { .. } | TaskState::Elsewhere => {
            Some(chrono::Utc::now())
        }
        TaskState::Finished { at, .. } => match t.finished_at {
            Some(f) => Some(f),
            // Launched here: the view saw it end.
            None if t.owned.is_some() && !t.orphaned => Some(at),
            None => None,
        },
    };
    match (t.started_at, end) {
        (Some(a), Some(b)) => duration_text((b - a).num_seconds().max(0) as u64),
        _ => "–".to_string(),
    }
}

/// How long ago `then` was, as of `now`: `just now`, `3 min ago`,
/// `2 h ago`, `4 d ago`.
pub fn age_text(then: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> String {
    let secs = (now - then).num_seconds().max(0);
    match secs {
        0..60 => "just now".to_string(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

/// Seconds as `mm:ss`, or `h:mm:ss` from an hour.
pub fn duration_text(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

/// The flag count of a card: `⚑ n`, or `⚑ –` while none was raised
/// (nothing a launched engine runs emits flags yet: a dash, not a zero
/// that suggests something was checked). `packed` drops the space.
fn flag_part(t: &ViewTask, packed: bool, p: Palette) -> Option<(String, Style)> {
    if t.flags.is_empty() {
        return None;
    }
    let style = t.max_severity().map_or(p.muted(), |s| p.severity(s));
    let sp = if packed { "" } else { " " };
    Some((
        format!("{}{sp}{}", govrun_tui::glyph("⚑", "!"), t.flags.len()),
        style,
    ))
}

/// A card's counts: every call in the task's word (`1 recorded`, `3
/// checked`), then the security state when there is any, so a background
/// agent's block shows without focusing it: `1 blocked` (`1 would block`
/// observed) and `1 flagged` only when above zero, and `enforced` only on
/// an enforced agent. Parts that do not fit go whole from the end; the
/// count stays.
fn counts_line(t: &ViewTask, width: usize, p: Palette) -> Vec<Span<'static>> {
    // Only what is above zero: a card with nothing to count has no third
    // line (the caller drops the empty one).
    let mut parts: Vec<(String, Style)> = Vec::new();
    if t.checked() > 0 {
        parts.push((
            format!("{} {}", t.checked(), counter_word(t)),
            p.secondary(),
        ));
    }
    if t.deny > 0
        && let Some((b, style)) = blocked_part(t, p)
    {
        parts.push((b, style));
    }
    if let Some(floor) = floor_part(t, p) {
        parts.push(floor);
    }
    let waiting = t.ask + u32::from(t.waiting.is_some());
    if waiting > 0 {
        parts.push((format!("{waiting} waiting"), p.ask()));
    }
    if !t.flags.is_empty() {
        let style = t.max_severity().map_or(p.muted(), |s| p.severity(s));
        parts.push((format!("{} flagged", t.flags.len()), style));
    }
    let drop: Vec<usize> = (1..parts.len()).rev().collect();
    fit_parts(&parts, &drop, width)
}

/// A card's second line: the engine (in its colour), the model and the
/// zone word; an agent running in another govrun window adds `other
/// window` in muted text. The model goes first when there is no room, then
/// the zone. While a stop is under way its word leads the line.
#[cfg_attr(not(test), allow(dead_code))]
fn card_detail(t: &ViewTask, width: usize, compact: bool, p: Palette) -> Vec<Span<'static>> {
    card_detail_with(t, width, compact, None, p)
}

/// [`card_detail`] with the branch text after the model (an agent alone in
/// its folder, named like it: the group line is gone and the branch moves
/// here; the model gives way before it).
fn card_detail_with(
    t: &ViewTask,
    width: usize,
    compact: bool,
    branch: Option<&str>,
    p: Palette,
) -> Vec<Span<'static>> {
    // A DONE card says how it ended and how long ago, so an earlier
    // session's agent never reads as one still here: `stopped by you · 3
    // min ago · opencode` (the engine goes first when there is no room).
    if let TaskState::Finished { at, .. } = t.state {
        let word = state_word(t);
        let when = t.finished_at.unwrap_or(at);
        let mut parts = vec![
            (word.clone(), state_style(t, &word, p)),
            (age_text(when, chrono::Utc::now()), p.muted()),
        ];
        // Another engine's card names it; the native harness is the
        // default and says nothing.
        if t.engine != govrun_core::EngineId::Native {
            parts.push((engine_tab_word(t.engine).to_string(), p.engine(t.engine)));
        }
        // The compact rail keeps the age: the glyph says the state.
        let drop: &[usize] = if compact { &[2, 0] } else { &[2, 1] };
        return fit_parts(&parts, drop, width);
    }
    let pair = t.model_pair();
    let model = sanitize(if t.model.is_empty() { "-" } else { &pair });
    // `<engine> · <state> · <model>`: the engine only when it is not the
    // native harness (the product name is the header's).
    let mut parts: Vec<(String, Style)> = Vec::new();
    let mut drop = Vec::new();
    if t.engine != govrun_core::EngineId::Native {
        parts.push((engine_tab_word(t.engine).to_string(), p.engine(t.engine)));
    }
    let word = tile_state_word(t);
    let state_at = parts.len();
    parts.push((word.clone(), state_style(t, &word, p)));
    if !compact && !in_setup(t) {
        // The model goes before the branch: the group line is gone, and
        // the column has the model.
        drop.push(parts.len());
        parts.push((model, p.secondary()));
        if let Some(b) = branch {
            drop.push(parts.len());
            parts.push((sanitize(b), p.muted()));
        }
    }
    // The mode is the column's: the card says name, state and model.
    if t.is_elsewhere() {
        // Where it runs matters more than the state word, then the engine.
        drop.push(state_at);
        parts.push(("other window".to_string(), p.muted()));
    }
    // Last, the engine's name (the glyph and the state say the rest).
    if state_at > 0 {
        drop.push(0);
    }
    fit_parts(&parts, &drop, width)
}

/// The rail lines for one agent's card, cut to `width` columns:
/// the state glyph and the agent's name; the engine (when not the native
/// harness), state and model; the counts, only when above zero. The selected card gets the accent bar and the tinted
/// background. `compact` (narrow terminals) drops the model.
#[cfg_attr(not(test), allow(dead_code))]
pub fn rail_lines(
    t: &ViewTask,
    selected: bool,
    width: usize,
    compact: bool,
    p: Palette,
) -> Vec<Line<'static>> {
    card_lines(t, selected, false, width, compact, p)
}

/// [`rail_lines`], with `hovered` tinting a card under the pointer.
pub fn card_lines(
    t: &ViewTask,
    selected: bool,
    hovered: bool,
    width: usize,
    compact: bool,
    p: Palette,
) -> Vec<Line<'static>> {
    card_lines_at(t, selected, hovered, width, compact, Wait::still(p), p)
}

/// [`card_lines`] on the app clock `wait`: an agent with a call in flight
/// shows the rolling dots before its name instead of its state glyph.
pub fn card_lines_at(
    t: &ViewTask,
    selected: bool,
    hovered: bool,
    width: usize,
    compact: bool,
    wait: Wait,
    p: Palette,
) -> Vec<Line<'static>> {
    card_lines_with(t, selected, hovered, width, compact, wait, None, p)
}

/// [`card_lines_at`] with the branch on the second line.
#[allow(clippy::too_many_arguments)]
pub fn card_lines_with(
    t: &ViewTask,
    selected: bool,
    hovered: bool,
    width: usize,
    compact: bool,
    wait: Wait,
    branch: Option<&str>,
    p: Palette,
) -> Vec<Line<'static>> {
    // One marker on the selected card's first row, its column reserved on
    // every other row and card.
    let marker = if selected {
        Span::styled(selected_marker(), p.accent())
    } else {
        Span::raw(" ")
    };
    let bar = Span::raw(" ");
    // Without colour the selected card is its plain marker and bold name:
    // nothing else is restyled, so the marker never renders bold.
    let bg = if selected && !p.color() {
        Style::default()
    } else if selected {
        p.selected_card()
    } else if hovered {
        p.hover()
    } else {
        Style::default()
    };
    let name = sanitize(if t.name.is_empty() { "-" } else { &t.name });
    let lead = if compact { 3 } else { 4 };
    let mut spans1 = vec![marker];
    if !compact {
        spans1.push(Span::raw(" "));
    }
    // The selected row's first span is bold; no other name is.
    let name_style = if selected {
        p.text().add_modifier(Modifier::BOLD)
    } else {
        p.text()
    };
    let (glyph, lead) = match in_flight(t) {
        Some(_) => (govrun_tui::waiting_dots(wait.tick, wait.style), lead + 2),
        None => (vec![glyph_span(t, p)], lead),
    };
    spans1.extend(glyph);
    spans1.extend([
        Span::raw(" "),
        Span::styled(fit(&name, width.saturating_sub(lead)), name_style),
    ]);
    let indent = if compact { " " } else { "   " };
    let mut spans2 = vec![bar.clone(), Span::raw(indent)];
    spans2.extend(card_detail_with(
        t,
        width.saturating_sub(1 + indent.len()),
        compact,
        branch,
        p,
    ));
    let mut spans3 = vec![bar, Span::raw(indent)];
    let counts = counts_line(t, width.saturating_sub(1 + indent.len()), p);
    let has_counts = !counts.is_empty();
    spans3.extend(counts);
    let mut lines = vec![
        pad_line(clip_spans(spans1, width), width, bg),
        pad_line(clip_spans(spans2, width), width, bg),
    ];
    // The third line only when there is something above zero to say.
    if has_counts {
        lines.push(pad_line(clip_spans(spans3, width), width, bg));
    }
    lines
}

/// The selection marker, in the accent, before the selected row.
pub const SELECTED_MARKER: &str = "▸";

/// A rail section label: an uppercase heading and nothing after it (no
/// rules inside the rail).
pub fn section_label(name: &str, width: usize, p: Palette) -> Line<'static> {
    clip_spans(vec![Span::styled(format!(" {name}"), p.heading())], width)
}

/// The state legend's items, in the order they are packed.
const LEGEND_STATES: &[(&str, GlyphTone, &str)] = &[
    ("●", GlyphTone::Accent, "active"),
    ("◐", GlyphTone::Muted, "idle"),
    (WAITING_GLYPH, GlyphTone::Warning, "waiting"),
    ("✓", GlyphTone::Accent, "done"),
    ("✗", GlyphTone::Error, "failed"),
    ("■", GlyphTone::Muted, "stopped"),
    ("○", GlyphTone::Warning, "orphaned"),
];

/// The compact rail's state legend: the four states that matter most.
const LEGEND_STATES_COMPACT: &[(&str, GlyphTone, &str)] = &[
    ("●", GlyphTone::Accent, "active"),
    ("◐", GlyphTone::Muted, "idle"),
    ("✓", GlyphTone::Accent, "done"),
    ("✗", GlyphTone::Error, "failed"),
];

/// The rail's legend at its bottom: the state glyphs in their colours
/// (`● active  ◐ idle  ◔ waiting`, `✓ done  ✗ failed  ■ stopped`) packed
/// on two lines, whole items only; then, in the full rail, the counts
/// line's glyphs `✓ allow  ✗ deny  ? ask  ⚑ flags` in grey.
pub fn legend_lines(width: usize, compact: bool, p: Palette) -> Vec<Line<'static>> {
    let items = if compact {
        LEGEND_STATES_COMPACT
    } else {
        LEGEND_STATES
    };
    // The full rail keeps every state (`○ orphaned` included) on up to
    // three lines; the compact one keeps two.
    let max_lines = if compact { 2 } else { 3 };
    let mut lines: Vec<Vec<Span<'static>>> = vec![vec![Span::raw(" ")]];
    for (glyph, tone, word) in items {
        let item_w = glyph.width() + 1 + word.width();
        let line = lines.last_mut().expect("one line");
        let used = Line::from(line.clone()).width();
        let gap = if line.len() > 1 { 2 } else { 0 };
        if used + gap + item_w > width {
            if lines.len() == max_lines {
                break;
            }
            lines.push(vec![Span::raw(" ")]);
        }
        let line = lines.last_mut().expect("one line");
        if line.len() > 1 {
            line.push(Span::raw("  "));
        }
        line.push(Span::styled(state_plain(glyph).to_string(), tone.style(p)));
        line.push(Span::styled(format!(" {word}"), p.muted()));
    }
    let mut out: Vec<Line<'static>> = lines.into_iter().map(|l| clip_spans(l, width)).collect();
    if !compact {
        let item = |glyph: &'static str, word: &'static str| {
            vec![
                Span::styled(state_plain(glyph), p.secondary()),
                Span::styled(format!(" {word}"), p.muted()),
            ]
        };
        let mut spans = vec![Span::raw(" ")];
        spans.extend(item("✓", "allow  "));
        spans.extend(item("✗", "deny  "));
        spans.extend(item("?", "ask  "));
        spans.extend(item("⚑", if width >= 50 { "flags  " } else { "flags" }));
        // The decision model's tag on a call.
        // (the `?` list has the room, the narrow rail does not).
        if width >= 50 {
            let tag = p.decision_tag();
            spans.push(Span::styled(tag.0, tag.1));
            spans.push(Span::styled(" decision model", p.muted()));
        }
        out.push(clip_spans(spans, width));
    }
    out
}

/// The rail's lines, with where each card starts and what each line is.
pub struct RailBlock {
    pub lines: Vec<Line<'static>>,
    /// The selected card's first line.
    pub selected_at: Option<usize>,
    /// The first line of every card.
    pub starts: Vec<usize>,
    /// What a click on each line reaches.
    pub targets: Vec<Option<Target>>,
    /// Narrower targets on a line (its engine words): line, column,
    /// width, target; drawn over the line's own.
    pub words: Vec<(usize, u16, u16, Target)>,
}

/// The engines the rail's `n  run another engine` line names: those
/// detected here, in the form's order, when other engines are on.
pub fn other_engines(app: &App) -> Vec<govrun_core::EngineId> {
    if !app.ctx.other_engines {
        return Vec::new();
    }
    let mut ids: Vec<govrun_core::EngineId> = app
        .ctx
        .detected
        .iter()
        .map(|d| d.id)
        .filter(|id| *id != govrun_core::EngineId::Native)
        .collect();
    ids.sort_by_key(|id| id.rank());
    ids.dedup();
    ids
}

/// The rail's permanent affordance under the agents: `n  run another
/// engine · Claude Code · Codex`, the key in the key style and the rest
/// muted; `n  another engine` where that does not fit. Returns the line
/// and each engine word's column and width.
pub fn another_engine_line(
    engines: &[govrun_core::EngineId],
    width: usize,
    p: Palette,
) -> (Line<'static>, Vec<(u16, u16, govrun_core::EngineId)>) {
    let lead = || vec![Span::raw(" "), Span::styled("n", p.key()), Span::raw("  ")];
    let mut spans = lead();
    spans.push(Span::styled("run another engine", p.muted()));
    let mut words = Vec::new();
    for id in engines {
        spans.push(Span::styled(" · ", p.muted()));
        let x = Line::from(spans.clone()).width() as u16;
        let word = engine_tab_word(*id);
        let w = word.width() as u16;
        spans.push(Span::styled(word.to_string(), p.muted()));
        words.push((x, w, *id));
    }
    // Engine words go from the end until the line fits; with none left
    // that fit, the short form.
    while !words.is_empty() && Line::from(spans.clone()).width() > width {
        spans.truncate(spans.len() - 2);
        words.pop();
    }
    if Line::from(spans.clone()).width() <= width {
        return (Line::from(spans), words);
    }
    let mut short = lead();
    short.push(Span::styled("another engine", p.muted()));
    (clip_spans(short, width), Vec::new())
}

/// Every rail line: section labels and cards, in rail order (AGENTS, then
/// DONE at the bottom). AGENTS holds every live agent, this window's first,
/// then those another launcher window runs, under a `<dir> · <git>`
/// heading per workspace (one workspace too, so the branch always shows). DONE is
/// one header row, `DONE (n) ▸` while collapsed and `DONE (n) ▾` with its
/// cards under it while `history_open`. Returns the lines, the index of
/// the selected card's first line, and the first line of every card.
#[cfg_attr(not(test), allow(dead_code))]
pub fn rail_block(
    app: &App,
    order: &[usize],
    width: usize,
    history_open: bool,
    p: Palette,
) -> (Vec<Line<'static>>, Option<usize>, Vec<usize>) {
    let b = rail_block_full(app, order, width, history_open, p);
    (b.lines, b.selected_at, b.starts)
}

/// [`rail_block`], with each line's click target.
pub fn rail_block_full(
    app: &App,
    order: &[usize],
    width: usize,
    history_open: bool,
    p: Palette,
) -> RailBlock {
    let mut b = RailBlock {
        lines: Vec::new(),
        selected_at: None,
        starts: Vec::new(),
        targets: Vec::new(),
        words: Vec::new(),
    };
    // Under the agents, above DONE: how to run another engine, always.
    let engines = other_engines(app);
    let affordance = |b: &mut RailBlock| {
        let (line, words) = another_engine_line(&engines, width, p);
        let at = b.lines.len();
        b.lines.push(line);
        b.targets.push(Some(Target::NewAgent(None)));
        for (x, w, id) in words {
            b.words.push((at, x, w, Target::NewAgent(Some(id))));
        }
        b.lines.push(Line::raw(""));
        b.targets.push(None);
    };
    let mut offered = false;
    let mut section: Option<&str> = None;
    let compact = width <= layout::RAIL_WIDTH_COMPACT as usize;
    let is_done = |i: usize| matches!(app.tasks[i].state, TaskState::Finished { .. });
    let done_total = order.iter().filter(|&&i| is_done(i)).count();
    // Every agent the rail lists: live ones (this window's and other
    // windows') and finished ones; the running count alone where the rail
    // is too narrow for both.
    let counts = Counts {
        running: order.len() - done_total,
        done: done_total,
        waiting: 0,
    };
    // The frame's title says Agents; the first row is the counts alone.
    let full_label = counts_text(counts);
    let agents_label = if full_label.width() + 2 <= width {
        full_label
    } else {
        format!("{} running", counts.running)
    };
    let mut last_ws: Option<std::path::PathBuf> = None;
    let push = |b: &mut RailBlock, line: Line<'static>, t: Option<Target>| {
        b.lines.push(line);
        b.targets.push(t);
    };
    for &i in order {
        let t = &app.tasks[i];
        let name = if is_done(i) { "Done" } else { "Agents" };
        if section != Some(name) {
            section = Some(name);
            if name == "Done" {
                if !offered {
                    affordance(&mut b);
                    offered = true;
                }
                let hovered = app.hover == Some(Target::DoneToggle);
                let mut label = history_label(done_total, history_open, width, p);
                if hovered {
                    label = pad_line(label, width, p.hover());
                }
                push(&mut b, label, Some(Target::DoneToggle));
            } else {
                push(&mut b, section_label(&agents_label, width, p), None);
            }
        }
        // The folder and its git text over its agents, one workspace or
        // many, so the focused agent's branch is always on screen.
        // Grouped by the folder the heading shows (an agent with no
        // folder recorded shares the view's own).
        let ws = app.git_dir_of(t);
        // One agent alone in its folder and named like it: no group line,
        // its branch goes on the card.
        let base = crate::model::basename(&ws);
        let alone = name == "Agents"
            && sanitize(&t.name) == sanitize(&base)
            && order
                .iter()
                .filter(|&&j| !is_done(j) && app.git_dir_of(&app.tasks[j]) == ws)
                .count()
                == 1;
        let card_branch = if alone { app.git_text_of(t) } else { None };
        if name == "Agents" && last_ws.as_ref() != Some(&ws) {
            last_ws = Some(ws);
            if !alone {
                push(
                    &mut b,
                    workspace_heading(&base, app.git_text_of(t).as_deref(), width, p),
                    None,
                );
            }
        }
        if name == "Done" && !history_open {
            continue;
        }
        let selected = Some(t.id) == app.selected;
        if selected {
            b.selected_at = Some(b.lines.len());
        }
        b.starts.push(b.lines.len());
        // A card being dragged stays highlighted until it is dropped.
        let hovered = app.hover == Some(Target::RailCard(t.id))
            || app.drag.and_then(|d| d.dragging()) == Some(t.id);
        for line in card_lines_with(
            t,
            selected,
            hovered,
            width,
            compact,
            app.wait(),
            card_branch.as_deref(),
            p,
        ) {
            push(&mut b, line, Some(Target::RailCard(t.id)));
        }
        // Its subagents, one level in: name and state word.
        for line in subagent_lines(app, t, width, p) {
            push(&mut b, line, Some(Target::RailCard(t.id)));
        }
        // One blank row between cards.
        push(&mut b, Line::raw(""), None);
    }
    if b.lines.is_empty() {
        // One muted sentence that says what will appear.
        for row in wrap_words(RAIL_EMPTY, width.saturating_sub(3)) {
            push(&mut b, Line::styled(format!("   {row}"), p.muted()), None);
        }
        push(&mut b, Line::raw(""), None);
    }
    if !offered {
        affordance(&mut b);
    }
    b
}

/// The rows under a parent's rail card: each subagent it started, one
/// level in, as `name · state word` (at most
/// [`crate::model::RAIL_SUBAGENTS`], then `+n more`). A click on a row
/// reaches the parent's card: a listed subagent has no card of its own.
pub fn subagent_lines(app: &App, t: &ViewTask, width: usize, p: Palette) -> Vec<Line<'static>> {
    const INDENT: &str = "      ";
    let ids = crate::model::subagent_ids(t);
    let cap = crate::model::RAIL_SUBAGENTS;
    let mut out = Vec::new();
    for id in ids.iter().take(cap) {
        let child = app.tasks.iter().find(|c| c.id == *id);
        let (name, word) = match child {
            Some(c) => (
                sanitize(if c.name.is_empty() {
                    "subagent"
                } else {
                    &c.name
                }),
                crate::model::state_word(c),
            ),
            None => ("subagent".to_string(), "started".to_string()),
        };
        let word_style = match child {
            Some(c) => state_style(c, &word, p),
            None => p.muted(),
        };
        let room = width.saturating_sub(INDENT.len() + 3 + word.width());
        let line = clip_spans(
            vec![
                Span::raw(INDENT),
                Span::styled(fit(&name, room.max(1)), p.secondary()),
                Span::styled(" · ", p.muted()),
                Span::styled(word, word_style),
            ],
            width,
        );
        out.push(line);
    }
    if ids.len() > cap {
        let more = format!("{INDENT}+{} more", ids.len() - cap);
        out.push(clip_spans(vec![Span::styled(more, p.muted())], width));
    }
    out
}

/// A workspace heading in the AGENTS section: `<dir> · <branch>` (the
/// directory alone outside a repository) in secondary text.
pub fn workspace_heading(
    base: &str,
    branch: Option<&str>,
    width: usize,
    p: Palette,
) -> Line<'static> {
    let text = match branch {
        Some(b) => format!("{} · {}", sanitize(base), sanitize(b)),
        None => sanitize(base),
    };
    Line::from(vec![
        Span::raw(" "),
        Span::styled(fit(&text, width.saturating_sub(1)), p.secondary()),
    ])
}

/// The DONE header: `DONE (n) ▸` collapsed, `DONE (n) ▾` expanded, with a
/// rule out to `width`.
pub fn history_label(n: usize, open: bool, width: usize, p: Palette) -> Line<'static> {
    let arrow = if open {
        govrun_tui::glyph("▾", "v")
    } else {
        govrun_tui::glyph("▸", ">")
    };
    section_label(&format!("Done ({n}) {arrow}"), width, p)
}

/// The agent-start watch subject, naming the engine once:
/// `started · opencode/big-pickle` when the model id carries the engine,
/// `started · claude-code · sonnet` when it does not, `started · codex`
/// without a model.
pub fn started_subject(engine: &str, model: &str) -> String {
    let model = model.trim();
    if model.is_empty() || model == engine {
        format!("started · {engine}")
    } else if model.starts_with(&format!("{engine}/")) {
        format!("started · {model}")
    } else {
        format!("started · {engine} · {model}")
    }
}

/// How a watch row is coloured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tone {
    Neutral,
    Allow,
    Deny,
    Ask,
    Severity(Severity),
}

/// One watch-pane row, already sanitized.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchRow {
    pub time: String,
    pub kind: &'static str,
    pub subject: String,
    pub outcome: String,
    pub tone: Tone,
}

/// The watch row for an event, worded like the app's audit rows (tool
/// name, decision, reason), or `None` for events the watch does not show.
pub fn watch_row(ev: &Event) -> Option<WatchRow> {
    let time = ev.at.with_timezone(&Local).format("%H:%M:%S").to_string();
    let row = |kind, subject: String, outcome: String, tone| WatchRow {
        time: time.clone(),
        kind,
        subject: sanitize(&subject),
        outcome: sanitize(&outcome),
        tone,
    };
    Some(match &ev.kind {
        EventKind::ToolCall {
            tool,
            command,
            paths,
            exit_code,
            ..
        } => {
            let detail = command
                .clone()
                .or_else(|| paths.first().cloned())
                .unwrap_or_default();
            let subject = if detail.is_empty() {
                tool.clone()
            } else {
                format!("{tool}  {detail}")
            };
            let (outcome, tone) = match exit_code {
                // The call ran; whether it was allowed is a verdict's to
                // say, and verdicts have their own rows.
                Some(0) => ("ran · exit 0".to_string(), Tone::Neutral),
                Some(c) => (format!("✗ exit {c}"), Tone::Ask),
                None => ("ran".to_string(), Tone::Neutral),
            };
            row("tool", subject, outcome, tone)
        }
        EventKind::Verdict {
            tool,
            verdict,
            rule,
            ..
        } => {
            let (mark, tone) = match verdict {
                VerdictKind::Allow => ("✓", Tone::Allow),
                VerdictKind::Deny => ("✗", Tone::Deny),
                VerdictKind::Ask => ("?", Tone::Ask),
            };
            let outcome = match rule {
                Some(r) => format!("{mark} {}  {r}", verdict.as_str()),
                None => format!("{mark} {}", verdict.as_str()),
            };
            row("verdict", tool.clone(), outcome, tone)
        }
        EventKind::Flag {
            severity,
            rule,
            what,
            ..
        } => row(
            "flag",
            what.clone(),
            format!(
                "{} {}  {rule}",
                govrun_tui::glyph("⚑", "!"),
                severity_str(*severity)
            ),
            Tone::Severity(*severity),
        ),
        EventKind::ModelCall {
            provider,
            model,
            cost_usd,
            input_tokens,
            output_tokens,
            ..
        } => {
            let name = format!("{provider}/{model}");
            if cost_usd.is_finite() && *cost_usd > 0.0 {
                row(
                    "spend",
                    name,
                    govrun_core::money::usd_text_f64(*cost_usd),
                    Tone::Neutral,
                )
            } else {
                row(
                    "model",
                    name,
                    format!("{} tok", input_tokens + output_tokens),
                    Tone::Neutral,
                )
            }
        }
        EventKind::UsageMissing { provider, model } => row(
            "model",
            format!("{provider}/{model}"),
            "cost unknown · no usage".to_string(),
            Tone::Neutral,
        ),
        EventKind::NetworkDestination {
            host,
            port,
            initiator,
            source,
        } => row(
            "egress",
            if govrun_core::config::is_local_host(host) {
                format!("{host}:{port} (local)")
            } else if source.is_named() {
                format!("{host}:{port} (named)")
            } else {
                format!("{host}:{port}")
            },
            format!("→ {initiator}"),
            Tone::Neutral,
        ),
        EventKind::SubagentSpawned { engine, model, .. } => row(
            "model",
            format!("sub-agent {} {model}", engine_tab_word(*engine)),
            String::new(),
            Tone::Neutral,
        ),
        EventKind::ChangeSet { files } => row(
            "files",
            format!("{} changed", files.len()),
            String::new(),
            Tone::Neutral,
        ),
        EventKind::Saved {
            source,
            tokens,
            usd,
            count,
        } => row(
            "saved",
            sanitize(source),
            format!(
                "{} · ≈ {} · {}",
                plural(*count, "saving", "savings"),
                govrun_core::tokens_text(*tokens),
                govrun_core::savings::usd2((usd.max(0.0) * 1_000_000.0).round() as u64)
            ),
            Tone::Neutral,
        ),
        // A row a newer GovRun wrote: not shown.
        EventKind::Unknown => return None,
        EventKind::AppLink { state, address } => {
            row("app", address.clone(), state.clone(), Tone::Neutral)
        }
        EventKind::Handover { to, .. } => row(
            "screen",
            "this terminal".to_string(),
            if to == "launcher" {
                "grew into the launcher".to_string()
            } else {
                "back to the harness alone".to_string()
            },
            Tone::Neutral,
        ),
        EventKind::LimitWait {
            provider, until, ..
        } => row(
            "limit",
            provider.clone(),
            match until {
                Some(at) => format!(
                    "waiting for the limit to reset · resumes at {}",
                    govrun_core::limits::clock(*at)
                ),
                None => "waiting for the limit to clear".to_string(),
            },
            Tone::Ask,
        ),
        EventKind::Undo {
            path,
            checkpoint,
            by,
        } => row(
            "files",
            format!("undone  {path}"),
            format!("from checkpoint {checkpoint} · by {by}"),
            Tone::Neutral,
        ),
        EventKind::Rewind { to_turn, files, by } => row(
            "files",
            format!("rewound to before turn {to_turn}"),
            format!(
                "{files} file{} restored · by {by}",
                if *files == 1 { "" } else { "s" }
            ),
            Tone::Neutral,
        ),
        EventKind::Image {
            source,
            path,
            bytes,
            media_type,
            ..
        } => row(
            "image",
            format!("img  {path}"),
            format!("{media_type} · {bytes} bytes · from {source}"),
            Tone::Neutral,
        ),
        EventKind::Learning {
            approach, check, ..
        } => row(
            "learning",
            "recorded for learning".to_string(),
            format!("approach {approach} · check {check}"),
            Tone::Neutral,
        ),
        EventKind::Rating {
            value, approach, ..
        } => row(
            "learning",
            format!("rated {value}"),
            format!("approach {approach}"),
            Tone::Neutral,
        ),
        EventKind::VerdictUnavailable { tool, reason } => row(
            "verdict",
            tool.clone(),
            format!("unchecked (app error)  {reason}"),
            Tone::Neutral,
        ),
        EventKind::ToolCallStarted { tool, summary, .. } => row(
            "tool",
            if summary.is_empty() {
                tool.clone()
            } else {
                format!("{tool}  {summary}")
            },
            "running".to_string(),
            Tone::Neutral,
        ),
        EventKind::TaskStarted { engine, model, .. } => row(
            "agent",
            started_subject(engine_tab_word(*engine), model),
            String::new(),
            Tone::Neutral,
        ),
        EventKind::TaskFinished {
            exit_code, reason, ..
        } => row(
            "agent",
            reason
                .unwrap_or_else(|| govrun_core::FinishReason::from_exit_code(*exit_code))
                .as_str()
                .to_string(),
            exit_code.map(|c| format!("exit {c}")).unwrap_or_default(),
            Tone::Neutral,
        ),
        EventKind::ContextUsage { used, window, .. } => row(
            "context",
            context_detail(*used, *window),
            String::new(),
            Tone::Neutral,
        ),
        EventKind::GuideApplied { source, tokens } => row(
            "guide",
            source.clone(),
            plural(*tokens, "token", "tokens"),
            Tone::Neutral,
        ),
        EventKind::ToolCallRepair {
            tool,
            how,
            repaired,
        } => row(
            "repair",
            format!("{tool} · {how}"),
            if *repaired { "repaired" } else { "not run" }.to_string(),
            Tone::Neutral,
        ),
        // A sensor's end: what it ran and how it went (a check, never a
        // verdict: neutral either way).
        EventKind::SensorFinished {
            command,
            ok,
            elapsed_ms,
        } => row(
            "sensor",
            command.clone(),
            format!(
                "{} · {}",
                if *ok { "passed" } else { "failed" },
                call_took_text(chrono::Duration::milliseconds(
                    i64::try_from(*elapsed_ms).unwrap_or(i64::MAX)
                ))
            ),
            Tone::Neutral,
        ),
        EventKind::LessonsApplied {
            count, sessions, ..
        } => row(
            "lessons",
            format!("{count} from {}", plural(*sessions, "session", "sessions")),
            String::new(),
            Tone::Neutral,
        ),
        EventKind::HookRan {
            name, outcome, ms, ..
        } => row(
            "hook",
            format!("{name} · {outcome}"),
            format!("{ms} ms"),
            if outcome.starts_with("deny") {
                Tone::Deny
            } else if outcome == "continue" {
                Tone::Neutral
            } else {
                Tone::Ask
            },
        ),
        EventKind::SensorRan { .. }
        | EventKind::SensorStarted { .. }
        | EventKind::Ask { .. }
        | EventKind::AskResolved { .. }
        | EventKind::ModelCallStarted { .. }
        | EventKind::Decision { .. }
        | EventKind::DecisionSlot { .. }
        | EventKind::KeyCheck { .. }
        | EventKind::Interrupted { .. } => {
            return None;
        }
    })
}

/// Where an ask is answered: the native harness takes y/n in its pane.
pub fn approve_where(t: &ViewTask) -> &'static str {
    if t.engine == govrun_core::EngineId::Native {
        govrun_tui::brand::APPROVE_IN_TILE_OR_APP
    } else {
        govrun_tui::brand::APPROVE_IN_APP
    }
}

/// [`approve_where`], naming the SecureVector app only when it is
/// connected: without it the native harness's tile is the one place.
pub fn approve_where_now(t: &ViewTask, connected: bool) -> &'static str {
    if t.engine == govrun_core::EngineId::Native && !connected {
        "answer y/n in the tile"
    } else {
        approve_where(t)
    }
}

/// One ask as the approval inbox keeps it: the tool, the command the
/// call's start named, the rule's words, and the answer once there is
/// one (`allow`, `deny`, or [`govrun_core::INTERRUPTED_REASON`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxAsk {
    pub tool: String,
    pub subject: String,
    pub rule: String,
    pub answer: Option<String>,
    /// When it was asked, or answered once it was (`HH:MM` local).
    pub at: String,
    /// The decision model's reading of it (`jev: risk low 0.94`), when
    /// one was asked.
    pub decision: Option<String>,
    /// The decision model that answered it (its short name), when one did.
    pub answered_by: Option<String>,
}

impl InboxAsk {
    /// The waiting line: `bash · ls · every shell call` (the rule's own
    /// words, without its `policy rule 1:` label).
    pub fn waiting_line(&self) -> String {
        let rule = strip_rule_label(&self.rule);
        [
            self.tool.as_str(),
            self.subject.as_str(),
            rule,
            self.decision.as_deref().unwrap_or_default(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// The answered line, as the harness's drawer reads it: `bash · ls ·
    /// asked → blocked · you`, `allowed by you`, or `not run ·
    /// interrupted` for an ask the turn's stop closed.
    pub fn answered_line(&self) -> String {
        let what = match self.answer.as_deref() {
            Some("allow") if self.answered_by.is_some() => format!(
                "allowed by {}",
                self.answered_by.as_deref().unwrap_or_default()
            ),
            Some("allow") => "allowed by you".to_string(),
            Some(a) if a == govrun_core::INTERRUPTED_REASON => format!(
                "{} · {}",
                govrun_core::NOT_RUN,
                govrun_core::INTERRUPTED_REASON
            ),
            _ => "blocked · you".to_string(),
        };
        [self.tool.as_str(), self.subject.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .chain(std::iter::once(format!("asked → {what}").as_str()))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// `every shell call` from `policy rule 1: every shell call`,
/// `test-tamper` from `behaviour rule test-tamper: <evidence>`; any other
/// rule text as it is.
fn strip_rule_label(rule: &str) -> &str {
    if let Some(rest) = rule.strip_prefix("behaviour rule ") {
        return rest.split_once(": ").map_or(rest, |(id, _)| id);
    }
    rule.strip_prefix("policy rule ")
        .and_then(|rest| rest.split_once(": "))
        .filter(|(n, text)| {
            !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) && !text.is_empty()
        })
        .map(|(_, text)| text)
        .unwrap_or(rule)
}

/// The task's asks, oldest first: each `ask` verdict opens one (its
/// subject from the latest start of the same tool), each `ask_resolved`
/// answers the oldest one still open.
pub fn inbox_asks(t: &ViewTask) -> Vec<InboxAsk> {
    let mut out: Vec<InboxAsk> = Vec::new();
    // The gate's id for each ask, once its `ask` row names it.
    let mut ids: Vec<Option<String>> = Vec::new();
    let mut started: Vec<(String, String)> = Vec::new();
    for e in &t.events {
        match &e.kind {
            EventKind::ToolCallStarted {
                tool,
                summary,
                subject,
            } => {
                let sub = if subject.is_empty() { summary } else { subject };
                let sub = sub
                    .strip_prefix(&format!("{tool} · "))
                    .unwrap_or(sub)
                    .to_string();
                started.retain(|(t, _)| t != tool);
                started.push((tool.clone(), sub));
            }
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Ask,
                rule,
                ..
            } => {
                ids.push(None);
                out.push(InboxAsk {
                    tool: tool.clone(),
                    subject: started
                        .iter()
                        .rev()
                        .find(|(t, _)| t == tool)
                        .map(|(_, s)| s.clone())
                        .unwrap_or_default(),
                    rule: rule
                        .clone()
                        .unwrap_or_else(|| "approval requested".to_string()),
                    answer: None,
                    at: stamp_text(e.at),
                    decision: None,
                    answered_by: None,
                });
            }
            // The decision model's reading of an ask, by its id.
            EventKind::Decision {
                model,
                answers,
                purpose,
                ..
            } => {
                if let Some(id) = purpose.strip_prefix("ask:")
                    && let Some(i) = ids.iter().position(|x| x.as_deref() == Some(id))
                {
                    let note = govrun_core::DecisionNote::from_audit(model, answers);
                    out[i].decision = Some(govrun_tui::sanitize(&note.text()));
                }
            }
            EventKind::Ask { tool, ask_id, .. } => {
                // The newest open ask of the tool still without an id.
                let open = (0..out.len())
                    .rev()
                    .find(|&i| out[i].answer.is_none() && out[i].tool == *tool && ids[i].is_none());
                if let Some(i) = open {
                    ids[i] = Some(ask_id.clone());
                }
            }
            EventKind::AskResolved {
                ask_id,
                answer,
                via,
            } => {
                // By its id when an `ask` row named it, else the oldest
                // open one (records without `ask` rows).
                let by_id = ids
                    .iter()
                    .position(|i| i.as_deref() == Some(ask_id.as_str()))
                    .filter(|&i| out[i].answer.is_none());
                let at = by_id.or_else(|| {
                    (0..out.len()).find(|&i| out[i].answer.is_none() && ids[i].is_none())
                });
                if let Some(i) = at.or_else(|| out.iter().position(|a| a.answer.is_none())) {
                    out[i].answer = Some(answer.clone());
                    out[i].at = stamp_text(e.at);
                    out[i].answered_by = via
                        .as_deref()
                        .and_then(|v| v.strip_prefix("decision:"))
                        .map(|m| govrun_tui::sanitize(&govrun_core::decision_short(m)));
                }
            }
            _ => {}
        }
    }
    out
}

/// The APPROVAL INBOX heading: `APPROVAL INBOX (1)`, and `APPROVAL
/// INBOX (0 · 1 answered)` once asks were answered, as the drawer says it.
pub fn inbox_heading(waiting: u32, answered: usize) -> String {
    if answered == 0 {
        format!("Approval Inbox ({waiting})")
    } else {
        format!("Approval Inbox ({waiting} · {answered} answered)")
    }
}

/// A token count as the harness's meter shows it: `82k` from a thousand
/// tokens, `260 tokens` below (where `0k` would say nothing), `0 tokens`
/// for none (never a bare `0`); built on [`govrun_core::tokens_text`], so
/// the column and the tile never differ.
pub fn used_tokens_text(n: u64) -> String {
    match n {
        0..=999 => format!("{n} tokens"),
        _ => govrun_core::tokens_text(n),
    }
}

/// `<used> of <window>`, as the harness's status line reads it: `260
/// tokens of 1M`, `82k of 200k`, `0 tokens of 1M` before the first call;
/// never `0 of 1M`, never `0k`, never `1000k`.
pub fn context_tokens(used: u32, window: u32) -> String {
    format!(
        "{} of {}",
        used_tokens_text(u64::from(used)),
        govrun_core::tokens_text(u64::from(window))
    )
}

/// `~4k of 1M`, `~744 tokens of 1M`: what a stopped turn had sent, as an
/// estimate (the audit's `interrupted` event), the way the tile's status
/// line reads it after Ctrl-C.
pub fn context_estimate(sent: u64, window: u32) -> String {
    format!(
        "~{} of {}",
        used_tokens_text(sent),
        govrun_core::tokens_text(u64::from(window))
    )
}

/// The ten-cell context bar for `pct` percent, `full` and `empty` as its
/// cells.
fn context_bar(pct: u32, full: char, empty: char) -> String {
    let filled = pct.div_ceil(10).min(10) as usize;
    std::iter::repeat_n(full, filled)
        .chain(std::iter::repeat_n(empty, 10 - filled))
        .collect()
}

/// `41% · 82k of 200k`, `0% · 3k of 1M`, `0% · 260 tokens of 1M`: a
/// context reading with the share and [`context_tokens`].
pub fn context_detail(used: u32, window: u32) -> String {
    format!(
        "{}% · {}",
        govrun_core::context_pct(used, window),
        context_tokens(used, window)
    )
}

/// The context window of `model` in tokens, from the bundled model
/// catalog; `None` for a model it does not list.
pub fn catalog_window(model: &str) -> Option<u32> {
    static CATALOG: std::sync::OnceLock<govrun_provider::Catalog> = std::sync::OnceLock::new();
    let catalog = CATALOG.get_or_init(govrun_provider::Catalog::bundled);
    catalog
        .get(model.trim())
        .map(|m| m.context_window)
        .filter(|w| *w > 0)
}

/// `CONTEXT ▓▓▓▓▓░░░░░ 41% · 82k of 200k · compacts at 60% · 3 spilled`,
/// with [`context_detail`] for the counts and `full`/`empty` as the bar's
/// ten cells.
pub fn context_usage_line(
    used: u32,
    window: u32,
    soft_cap_pct: u8,
    spills: u32,
    full: char,
    empty: char,
) -> String {
    let bar = context_bar(govrun_core::context_pct(used, window), full, empty);
    format!(
        "Context {bar} {} · compacts at {soft_cap_pct}% · {spills} spilled",
        context_detail(used, window)
    )
}

/// The context as an estimate, when no context reading came after it:
/// the request estimate of a model call in flight (the audit's
/// `model_call_started`, the number the tile's status line shows with a
/// `~` at the same moment), or what a stopped turn had sent (its
/// `interrupted` event). The column then shows it with a `~`, as the
/// tile does. `None` while the last word is a reading: a context row, the
/// call's own `model_call` (it measured; a failed call writes a context
/// row), or a started row without an estimate (older records, which say
/// nothing newer than the reading, so an older stop's estimate is not
/// shown either).
pub fn interrupted_estimate(t: &ViewTask) -> Option<u64> {
    t.events
        .iter()
        .rev()
        .find_map(|e| match e.kind {
            EventKind::ContextUsage { .. } | EventKind::ModelCall { .. } => Some(None),
            EventKind::Interrupted {
                tokens_sent_estimate,
                ..
            } => Some(Some(tokens_sent_estimate)),
            EventKind::ModelCallStarted { tokens_estimate } => {
                Some((tokens_estimate > 0).then_some(tokens_estimate))
            }
            _ => None,
        })
        .flatten()
}

/// CONTEXT & COST's context rows: the native harness's latest
/// `ContextUsage` as the pane's context line (bar 10 cells, coloured by
/// band: under 60 % muted, to 85 % warning, above danger), wrapped to
/// `w`. Before its first reading a native harness shows a real zero
/// (`CONTEXT ░░░░░░░░░░ 0% · 0 tokens of 1M`, the window from the model
/// catalog when it lists the model); after a turn stopped by Ctrl-C the
/// estimate it sent (`~4k of 1M`, see [`interrupted_estimate`]);
/// `context window: not tracked` is for an engine that reports none.
pub fn context_lines(t: &ViewTask, w: usize, p: Palette) -> Vec<Line<'static>> {
    let latest = t.events.iter().rev().find_map(|e| match e.kind {
        EventKind::ContextUsage {
            used,
            window,
            soft_cap_pct,
            spills,
            ..
        } => Some((used, window, soft_cap_pct, spills)),
        _ => None,
    });
    let estimate = interrupted_estimate(t);
    let (full, empty) = if p.color() {
        ('▓', '░')
    } else {
        ('#', '-')
    };
    let pct_of = |sent: u64, window: u32| {
        govrun_core::context_pct(u32::try_from(sent).unwrap_or(u32::MAX), window)
    };
    let Some((used, window, cap, spills)) = latest else {
        if t.engine != govrun_core::EngineId::Native {
            return vec![Line::styled(" context window: not tracked", p.muted())];
        }
        let bar0 = context_bar(0, full, empty);
        let line = match (estimate, catalog_window(&t.model)) {
            (Some(sent), Some(window)) => {
                let pct = pct_of(sent, window);
                format!(
                    "Context {} {pct}% · {}",
                    context_bar(pct, full, empty),
                    context_estimate(sent, window)
                )
            }
            (Some(sent), None) => format!("Context {bar0} 0% · ~{} sent", used_tokens_text(sent)),
            (None, Some(window)) => format!("Context {bar0} 0% · {}", context_tokens(0, window)),
            (None, None) => format!("Context {bar0} 0%"),
        };
        return wrap_parts(&line, " · ", w)
            .into_iter()
            .map(|row| bar_line(format!(" {row}"), p.muted(), p))
            .collect();
    };
    let (line, pct) = match estimate {
        // The stop came after the last reading: the estimate is the
        // newer fact, with the reading's cap and spills.
        Some(sent) => {
            let pct = pct_of(sent, window);
            (
                format!(
                    "Context {} {pct}% · {} · compacts at {cap}% · {spills} spilled",
                    context_bar(pct, full, empty),
                    context_estimate(sent, window)
                ),
                pct,
            )
        }
        None => (
            context_usage_line(used, window, cap, spills, full, empty),
            govrun_core::context_pct(used, window),
        ),
    };
    let style = if pct >= 60 { p.warning() } else { p.muted() };
    wrap_parts(&line, " · ", w)
        .into_iter()
        .map(|row| bar_line(format!(" {row}"), style, p))
        .collect()
}

/// A context row in `style`, its bar's fill in the accent and its track
/// in the border colour (the words keep `style`).
pub fn bar_line(row: String, style: Style, p: Palette) -> Line<'static> {
    if !p.color() || !row.contains(['▓', '░']) {
        return Line::styled(row, style);
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut kind = 0u8;
    let flush = |run: &mut String, kind: u8, spans: &mut Vec<Span<'static>>| {
        if run.is_empty() {
            return;
        }
        let text = std::mem::take(run);
        spans.push(match kind {
            1 => Span::styled(text, p.accent()),
            2 => Span::styled(text, p.border()),
            _ => Span::raw(text),
        });
    };
    for c in row.chars() {
        let k = match c {
            '▓' => 1,
            '░' => 2,
            _ => 0,
        };
        if k != kind {
            flush(&mut run, kind, &mut spans);
            kind = k;
        }
        run.push(c);
    }
    flush(&mut run, kind, &mut spans);
    Line::from(spans).style(style)
}

/// `text`'s `sep`-separated parts packed into rows of at most `width`
/// columns, whole parts only, so no row ends (or starts) with the
/// separator; a part wider than a row is word-wrapped on its own.
pub fn wrap_parts(text: &str, sep: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    let text = sanitize(text);
    for part in text.split(sep) {
        let joined = if row.is_empty() {
            part.to_string()
        } else {
            format!("{row}{sep}{part}")
        };
        if joined.width() <= width {
            row = joined;
            continue;
        }
        if !row.is_empty() {
            rows.push(std::mem::take(&mut row));
        }
        if part.width() <= width {
            row = part.to_string();
        } else {
            let mut pieces = wrap_words(part, width);
            row = pieces.pop().unwrap_or_default();
            rows.extend(pieces);
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// The watch rows of a task, oldest first. A started tool call shows only
/// while it has not finished (as `running`, or `not finished` once the
/// task ended); once its `ToolCall` arrives, that row stands for it.
pub fn watch_rows(t: &ViewTask) -> Vec<WatchRow> {
    let mut rows: Vec<Option<WatchRow>> = Vec::new();
    let mut open: Vec<(String, usize)> = Vec::new();
    let observed = enforcement_word(t) == "observed";
    // The last verdict per tool: a finished call's outcome reads as the
    // governance column words it, `recorded` (observed) or `no rule`,
    // `allow`, `deny`, `ask` (enforced), never a bare `ran`.
    let mut decided: std::collections::HashMap<String, VerdictKind> =
        std::collections::HashMap::new();
    for e in &t.events {
        if let EventKind::Verdict { tool, verdict, .. } = &e.kind {
            decided.insert(tool.clone(), *verdict);
        }
        let mut word: Option<&'static str> = None;
        if let EventKind::ToolCall { tool, .. } = &e.kind {
            word = Some(if observed {
                "recorded"
            } else {
                match decided.remove(tool) {
                    Some(VerdictKind::Allow) => "allow",
                    Some(VerdictKind::Deny) => "deny",
                    Some(VerdictKind::Ask) => "ask",
                    None => "no rule",
                }
            });
        }
        match &e.kind {
            EventKind::ToolCallStarted { tool, .. } => {
                open.push((tool.clone(), rows.len()));
            }
            EventKind::ToolCall { tool, .. } => {
                if let Some(i) = open.iter().position(|(t, _)| t == tool) {
                    let (_, at) = open.remove(i);
                    rows[at] = None;
                }
            }
            // A blocked call never runs: its verdict row stands for it.
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Deny,
                ..
            } => {
                if let Some(i) = open.iter().rposition(|(t, _)| t == tool) {
                    let (_, at) = open.remove(i);
                    rows[at] = None;
                }
            }
            _ => {}
        }
        let mut row = watch_row(e);
        if let (Some(r), Some(w)) = (row.as_mut(), word)
            && r.outcome.starts_with("ran")
        {
            r.outcome = w.to_string();
            r.tone = match w {
                "allow" => Tone::Allow,
                "deny" => Tone::Deny,
                "ask" => Tone::Ask,
                _ => Tone::Neutral,
            };
        }
        rows.push(row);
    }
    let ended = !(t.is_live() || t.is_elsewhere());
    rows.into_iter()
        .flatten()
        .map(|mut r| {
            if ended && r.outcome == "running" {
                r.outcome = "not finished".to_string();
            }
            r
        })
        .collect()
}

/// The colour of a watch row's kind column: grey; only the outcome
/// carries a state colour.
fn kind_style(_kind: &str, p: Palette) -> Style {
    p.secondary()
}

/// The watch table's header row.
pub fn watch_header(width: usize, p: Palette) -> Line<'static> {
    let (tw, kw) = (9, 8);
    let ow = (width / 3).max(10);
    let sw = width.saturating_sub(tw + kw + ow + 2);
    let text = format!(
        "{:<tw$}{:<kw$}{:<sw$} {:>ow$}",
        "Time", "Kind", "Subject", "Outcome"
    );
    pad_line(
        clip_spans(vec![Span::raw(text)], width),
        width,
        p.table_head().add_modifier(Modifier::BOLD),
    )
}

/// The watch row laid out in `width` columns: time, kind, subject, then
/// the outcome right-aligned. The kind is coloured by category and the
/// outcome by security state.
pub fn watch_line(r: &WatchRow, width: usize, p: Palette) -> Line<'static> {
    let style = match r.tone {
        Tone::Neutral => p.secondary(),
        Tone::Allow => p.allow(),
        Tone::Deny => p.deny(),
        Tone::Ask => p.ask(),
        Tone::Severity(s) => p.severity(s),
    };
    let (tw, kw) = (9, 8);
    let ow = (width / 3).max(10);
    let outcome = fit(&r.outcome, ow.min(r.outcome.width().max(1)));
    let subject_w = width.saturating_sub(tw + kw + outcome.width() + 1);
    let subject = fit(&r.subject, subject_w);
    let pad = subject_w.saturating_sub(subject.width()) + 1;
    clip_spans(
        vec![
            Span::styled(format!("{:<tw$}", r.time), p.muted()),
            Span::styled(format!("{:<kw$}", r.kind), kind_style(r.kind, p)),
            Span::styled(subject, p.text()),
            Span::raw(" ".repeat(pad)),
            Span::styled(outcome, style),
        ],
        width,
    )
}

/// Agent counts for the header bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Live agents this view launched.
    pub running: usize,
    pub done: usize,
    /// Live agents waiting for the user (an ask, or a harness prompt).
    pub waiting: usize,
}

impl Counts {
    /// The agents of this view, and only those: the ones it launched,
    /// running or finished. Agents another window runs and earlier
    /// sessions found under the same HOME are listed on the rail but are
    /// not this view's, so they are never counted.
    pub fn of(app: &App, order: &[usize]) -> Counts {
        let mut c = Counts::default();
        for &i in order {
            let t = &app.tasks[i];
            // A setup card still choosing a model has run nothing.
            if t.owned.is_none() || in_setup(t) {
                continue;
            }
            match t.state {
                TaskState::Finished { .. } => c.done += 1,
                _ => {
                    c.running += 1;
                    if t.ask > 0 || t.waiting.is_some() {
                        c.waiting += 1;
                    }
                }
            }
        }
        c
    }
}

/// The rail heading's counts: `2 running · 49 done`.
pub fn counts_text(c: Counts) -> String {
    format!("{} running · {} done", c.running, c.done)
}

/// The header: `◆ GovRun Launcher 0.1.0` and, at the right edge, only what
/// needs attention: the `N waiting` pill, or nothing. `Launcher` tells
/// this chrome from the harness it hosts (whose tile reads `harness`).
/// Never wider than `width`: the version goes first, then `Launcher`,
/// then the mode, then the model; the pill stays.
#[cfg_attr(not(test), allow(dead_code))]
pub fn header_line(
    version: &str,
    focus: Option<(&str, &str)>,
    waiting: usize,
    width: usize,
    p: Palette,
) -> Line<'static> {
    header_line_auto(version, focus, false, waiting, width, p)
}

/// The collapsed governance strip, right-aligned on the header row: the
/// Warden's strip face for `t` (reactions included), then `governance ·
/// n recorded · n waiting` (with ` · n blocked` and ` · n floor` when
/// above zero) and the dim hint `g opens` (`Ctrl-G, then g` while keys go
/// to a tile). Under 100 columns the hint goes,
/// then every count beyond `recorded`. Empty when `width` leaves no room
/// beside the title.
pub fn governance_strip(
    app: &App,
    t: Option<&ViewTask>,
    width: usize,
    p: Palette,
) -> Line<'static> {
    let mode = match p.depth {
        theme::Depth::None => govrun_mascot::ColorMode::None,
        theme::Depth::True => govrun_mascot::ColorMode::TrueColor,
        _ => govrun_mascot::ColorMode::Ansi256,
    };
    let view = warden_view(app, t);
    let face = govrun_mascot::strip(
        view.state,
        govrun_tui::warden_tick(view.state, view.tick),
        mode,
    );
    let face_spans = |face: &govrun_mascot::Frame| ansi_spans(&face.rows[0], &face.rows[0], p);
    let build = |counts: u8, hint: bool| {
        let mut spans = face_spans(&face);
        spans.push(Span::styled(" governance".to_string(), p.secondary()));
        if let Some(t) = t {
            let sep = || Span::styled(" · ".to_string(), p.muted());
            let waiting = t.ask + u32::from(t.waiting.is_some());
            spans.push(sep());
            spans.push(Span::styled(
                format!("{} {}", t.checked(), counter_word(t)),
                p.secondary(),
            ));
            if counts >= 1 {
                spans.push(sep());
                spans.push(Span::styled(
                    format!("{waiting} waiting"),
                    if waiting > 0 {
                        p.warning()
                    } else {
                        p.secondary()
                    },
                ));
                if t.deny > 0
                    && let Some((b, style)) = blocked_part(t, p)
                {
                    spans.push(sep());
                    spans.push(Span::styled(b, style));
                }
                if let Some((fl, style)) = floor_part(t, p) {
                    spans.push(sep());
                    spans.push(Span::styled(fl, style));
                }
            }
        }
        if hint {
            // While keys go to a tile `g` is typed into it: the way in is
            // Ctrl-G first.
            let hint = if app.typing {
                "   Ctrl-G, then g"
            } else {
                "   g opens"
            };
            spans.push(Span::styled(hint.to_string(), p.muted()));
        }
        spans.push(Span::raw(" "));
        Line::from(spans)
    };
    // Room beside `◆ GovRun Launcher 0.1.0` (and a gap).
    let room = width.saturating_sub(30);
    let tries: [(u8, bool); 3] = if width >= 100 {
        [(1, true), (1, false), (0, false)]
    } else {
        [(1, false), (0, false), (0, false)]
    };
    tries
        .into_iter()
        .map(|(c, h)| build(c, h))
        .find(|l| l.width() <= room)
        .unwrap_or_default()
}

/// The word the header shows after the mode, in the warning colour, while
/// the focused agent runs with auto-approve on.
pub const AUTO_APPROVE_WORD: &str = "auto-approve";

/// [`header_line`] with `auto`: the focused agent runs with auto-approve
/// on, so [`AUTO_APPROVE_WORD`] follows the mode (it goes with the mode).
pub fn header_line_auto(
    version: &str,
    focus: Option<(&str, &str)>,
    auto: bool,
    waiting: usize,
    width: usize,
    p: Palette,
) -> Line<'static> {
    // `N waiting` in the ask colour, as a word (no filled pill).
    let pill = (waiting > 0).then(|| format!("{waiting} waiting"));
    let pill_w = pill.as_ref().map_or(0, |t| t.width() + 1);
    let build = |launcher_on: bool, version_on: bool, model_on: bool, mode_on: bool| {
        let mut spans = vec![
            Span::styled(govrun_tui::glyph(" ◆ ", " * "), p.brand()),
            Span::styled(govrun_tui::PRODUCT, p.heading()),
        ];
        if launcher_on {
            spans.push(Span::styled(" Launcher", p.secondary()));
        }
        if version_on {
            spans.push(Span::styled(
                format!(" {}", sanitize(version)),
                p.secondary(),
            ));
        }
        if let Some((model, mode)) = focus {
            if model_on {
                spans.push(Span::raw("    "));
                spans.push(Span::styled(sanitize(model), p.secondary()));
            }
            if mode_on {
                spans.push(Span::raw(if model_on { "  " } else { "    " }));
                // The mode word; auto-approve stands in for it while on.
                let word = if auto {
                    AUTO_APPROVE_WORD.to_string()
                } else {
                    mode.to_string()
                };
                spans.push(Span::styled(word, p.secondary()));
            }
        }
        spans
    };
    let variants = [
        (true, true, true, true),
        (true, false, true, true),
        (false, false, true, true),
        (false, false, true, false),
        (false, false, false, false),
    ];
    let mut spans = variants
        .iter()
        .map(|&(l, v, m, z)| build(l, v, m, z))
        .find(|s| Line::from(s.clone()).width() + pill_w <= width)
        .unwrap_or_else(|| build(false, false, false, false));
    if let Some(pill) = pill {
        let used = Line::from(spans.clone()).width();
        let pad = width.saturating_sub(used + pill.width() + 1);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(pill, p.ask()));
    }
    pad_line(clip_spans(spans, width), width, p.header_bar())
}

/// The keys a focused form takes, as the footer lists them (`←/→ engine`
/// only while the form has an engine row).
pub const FORM_KEYS: &[(&str, &str)] = &[
    ("Enter", "launch"),
    ("Tab", "next field"),
    ("←/→", "engine"),
    ("Esc", "close"),
];

/// The footer as text, for tests.
#[cfg_attr(not(test), allow(dead_code))]
pub fn footer_line(app: &App, width: usize) -> Line<'static> {
    footer_parts(app, width).0
}

/// The footer and where its chips are (column, width, action): the mode
/// and its keys, the pending message, or the quit confirmation.
///
/// GovRun mode: `n new  s split  x stop  h done  w watch  g governance
/// c clear  ? keys  q quit  · Enter to type into <name>`; chips drop by
/// priority before anything is cut, so `q quit` always shows. Terminal
/// mode: `typing into <name> · Ctrl-G agents` (back to the launcher).
pub fn footer_parts(app: &App, width: usize) -> (Line<'static>, Vec<(u16, u16, FooterKey)>) {
    let p = app.palette;
    if let Some(ids) = &app.keep_ask {
        return (
            clip_spans(
                vec![Span::styled(
                    format!(" {}", crate::app::keep_question(ids.len())),
                    p.ask(),
                )],
                width,
            ),
            Vec::new(),
        );
    }
    if let Some(n) = app.quit_armed {
        let noun = if n == 1 { "agent" } else { "agents" };
        return (
            clip_spans(
                vec![Span::styled(
                    format!(" {n} {noun} running · q again quits"),
                    p.ask(),
                )],
                width,
            ),
            vec![(1, (width as u16).saturating_sub(1), FooterKey::Key('q'))],
        );
    }
    // The first Ctrl-C: the harness's words, until the window closes.
    // Not while the focused tile shows the same words itself (the native
    // harness, and its setup card, got that Ctrl-C too).
    if app.ctrl_c_pending(std::time::Instant::now()) && !app.tile_shows_ctrl_c_hint() {
        return (
            clip_spans(
                vec![Span::styled(
                    format!(" {}", crate::app::CTRL_C_HINT),
                    p.secondary(),
                )],
                width,
            ),
            Vec::new(),
        );
    }
    if let Some(m) = &app.message {
        return (
            clip_spans(
                vec![Span::styled(format!(" {}", sanitize(m)), p.warning())],
                width,
            ),
            Vec::new(),
        );
    }
    // A focused form or the help overlay swallows the view's keys: the
    // footer shows only the keys that act there.
    if let Some(form) = &app.form {
        let mut spans = vec![Span::raw(" ")];
        let mut first = true;
        let keys: Vec<(&str, &str)> = FORM_KEYS
            .iter()
            .copied()
            .filter(|(k, _)| *k != "←/→" || form.engine_row())
            .collect();
        for (k, what) in keys {
            if !first {
                spans.push(Span::raw("  "));
            }
            first = false;
            spans.push(Span::styled(k.to_string(), p.key()));
            spans.push(Span::styled(format!(" {what}"), p.muted()));
        }
        if app.welcome_only() {
            spans.push(Span::styled("  ", p.muted()));
            spans.push(Span::styled("Esc", p.key()));
            spans.push(Span::styled(" then ", p.muted()));
            spans.push(Span::styled("q", p.key()));
            spans.push(Span::styled(" quits", p.muted()));
        }
        return (clip_words(spans, width), Vec::new());
    }
    if app.help_open {
        let spans = vec![
            Span::raw(" "),
            Span::styled("Esc", p.key()),
            Span::styled(" or ", p.muted()),
            Span::styled("?", p.key()),
            Span::styled(" close help · ", p.muted()),
            Span::styled("q", p.key()),
            Span::styled(" quit", p.muted()),
        ];
        return (clip_spans(spans, width), Vec::new());
    }
    let hovered = |k: FooterKey| app.hover == Some(Target::Footer(k));
    let chip_bg = |k: FooterKey, s: Style| {
        if hovered(k) { p.hover().patch(s) } else { s }
    };
    if app.typing {
        let name = app.typing_target().unwrap_or_default();
        let lead = format!(" typing into {} · ", fit(&name, 24));
        let x = lead.width() as u16;
        let key = chip_bg(FooterKey::Back, p.key());
        let what = chip_bg(FooterKey::Back, p.muted());
        let spans = vec![
            Span::styled(lead, p.secondary()),
            Span::styled("Ctrl-G", key),
            Span::styled(" agents", what),
        ];
        let w = ("Ctrl-G agents").width() as u16;
        return (clip_spans(spans, width), vec![(x, w, FooterKey::Back)]);
    }
    // Four hints; `s`, `g`, `h`, `w`, `c`, Enter and Ctrl-G still work
    // and `?` lists them. (key, what, priority: lower drops first)
    let hints: Vec<(char, String, u8)> = vec![
        ('n', "new".into(), 9),
        ('x', "stop".into(), 7),
        ('?', "keys".into(), 6),
        ('q', "quit".into(), 10),
    ];
    // The way back into the focused agent is in `?` (Enter, Ctrl-G).
    let mut keep: Vec<bool> = vec![true; hints.len()];
    // The column hid itself for the tiles: the footer says why, ranked
    // over every chip but `n` and `q`.
    let note = app.column_note().map(|n| format!("· {n}"));
    let mut keep_note = note.is_some();
    let note_w = note.as_ref().map_or(0, |n| n.width() + 2);
    let total = |keep: &[bool], keep_note: bool| {
        let mut w = 1 + if keep_note { note_w } else { 0 };
        for (i, (_, what, _)) in hints.iter().enumerate() {
            if keep[i] {
                w += 1 + 1 + what.width() + 2;
            }
        }
        w
    };
    while total(&keep, keep_note) > width {
        // The note ranks under `n` and `q`.
        let lowest = hints
            .iter()
            .enumerate()
            .filter(|(i, _)| keep[*i])
            .min_by_key(|(_, h)| h.2);
        match lowest {
            Some((_, h)) if keep_note && h.2 >= 9 => keep_note = false,
            Some((idx, _)) => keep[idx] = false,
            None if keep_note => keep_note = false,
            None => break,
        }
    }
    let mut spans = vec![Span::raw(" ")];
    let mut chips = Vec::new();
    let mut x: u16 = 1;
    for (i, (key, what, _)) in hints.iter().enumerate() {
        if !keep[i] {
            continue;
        }
        let k = FooterKey::Key(*key);
        let label = format!(" {what}");
        spans.push(Span::styled(key.to_string(), chip_bg(k, p.key())));
        spans.push(Span::styled(label.clone(), chip_bg(k, p.muted())));
        spans.push(Span::raw("  "));
        let w = (1 + label.width()) as u16;
        chips.push((x, w, k));
        x += w + 2;
    }
    if keep_note && let Some(n) = note {
        // After the chips' own two-space gap.
        spans.push(Span::styled(n, p.muted()));
    }
    // The focused agent's `model · effort · mode` on the left in the
    // secondary colour, the hints moved to the right edge, where both fit.
    // A native harness tile shows that line in its own footer, so the
    // launcher leaves it out there (one source); the hints keep the row.
    if let Some(left) = app
        .selected_task()
        .filter(|t| t.engine != govrun_core::EngineId::Native)
        .map(footer_model)
    {
        if spans.last().is_some_and(|s| s.content == "  ") {
            spans.pop();
        }
        let hints_w = Line::from(spans.clone()).width();
        let left_w = left.width() + 1;
        if left_w + 2 + hints_w <= width {
            let start = width - hints_w;
            let shift = start as u16;
            let mut line = vec![Span::raw(" "), Span::styled(left, p.secondary())];
            line.push(Span::raw(" ".repeat(start - left_w)));
            line.extend(spans);
            let chips = chips
                .into_iter()
                .map(|(x, w, k)| (x + shift, w, k))
                .collect();
            return (clip_spans(line, width), chips);
        }
    }
    (clip_spans(spans, width), chips)
}

/// The footer's fact about the focused agent: `claude-sonnet-5 · effort
/// high · observed` for the native harness (`effort –` when unset), `model
/// · mode` for other engines.
pub fn footer_model(t: &ViewTask) -> String {
    let pair = t.model_pair();
    let model = sanitize(if t.model.trim().is_empty() {
        "-"
    } else {
        &pair
    });
    let mode = govrun_tui::mode_display(enforcement_word(t));
    if t.engine == govrun_core::EngineId::Native {
        // Effort only when set, never `effort –`.
        match t.effort.as_deref() {
            Some(e) => format!("{model} · effort {} · {mode}", sanitize(e)),
            None => format!("{model} · {mode}"),
        }
    } else {
        format!("{model} · {mode}")
    }
}

/// The text after `label` in a governance section line.
fn gov_label(label: &str, p: Palette) -> Span<'static> {
    Span::styled(format!(" {label:<18} "), p.heading())
}

fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// Spend and model calls on an engine that reports neither.
pub const SPEND_NOT_REPORTED: &str = "spend and model calls: not reported by this engine";

/// The governance block for `t`, in the app's wording and order: the
/// summary, then CONTEXT & COST, TOOL CALLS, EGRESS and APPROVAL INBOX.
/// `collapsed` gives the one-line form for narrow terminals.
pub fn governance_lines(
    t: &ViewTask,
    connected: bool,
    width: usize,
    collapsed: bool,
    p: Palette,
) -> Vec<Line<'static>> {
    let egress: Vec<&Event> = t
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::NetworkDestination { .. }))
        .collect();
    let egress_blocked = t
        .events
        .iter()
        .filter(|e| {
            matches!(
                &e.kind,
                EventKind::Flag {
                    where_to: Some(_),
                    ..
                }
            )
        })
        .count();
    let waiting = t.ask + u32::from(t.waiting.is_some());
    let enforce = enforcement_word(t);
    let observed = enforce == "observed";
    if collapsed {
        // The one summary format of the narrow terminals.
        return vec![one_line_summary(t, width, p)];
    }
    let mut lines = Vec::new();
    // Summary, as the app's drawer header puts it.
    let summary = if waiting > 0 {
        format!(" {} · {waiting} waiting for you", counter_phrase(t))
    } else {
        format!(" {}", counter_phrase(t))
    };
    let mut sum_spans = vec![Span::styled(summary, p.secondary())];
    // An enforced task whose app has no rules for it: say so beside the
    // chip, so `enforced` never reads as "something was checked".
    // The mode word as plain text, never a pill.
    let chip_text = governance_text(t);
    let used: usize =
        sum_spans.iter().map(|s| s.content.width()).sum::<usize>() + chip_text.width() + 1;
    if used <= width {
        sum_spans.push(Span::raw(" ".repeat(width - used)));
        sum_spans.push(Span::styled(chip_text, p.pill(theme::TEXT_SECONDARY)));
    }
    lines.push(clip_spans(sum_spans, width));

    // 1. Context & Cost.
    let model = if t.model.is_empty() { "-" } else { &t.model };
    let stage = live_word(t);
    let mut cost = vec![
        gov_label("Context & Cost", p),
        Span::styled(sanitize(model), p.text()),
        Span::styled(" · ", p.muted()),
    ];
    if t.model_calls == 0 && !reports_spend(t) {
        cost.push(Span::styled(SPEND_NOT_REPORTED, p.muted()));
    } else {
        cost.push(Span::styled(spend_text(t), p.spend()));
        cost.push(Span::styled(
            format!(" · {}", plural(t.model_calls, "model call", "model calls")),
            p.secondary(),
        ));
    }
    cost.push(Span::styled(" · ", p.muted()));
    cost.push(Span::styled(stage.clone(), state_style(t, &stage, p)));
    // More than one terminal shows this harness.
    if t.screens > 1 {
        cost.push(Span::styled(" · ", p.muted()));
        cost.push(Span::styled(
            format!("screens: {}", t.screens),
            p.secondary(),
        ));
    }
    lines.push(clip_spans(cost, width));

    // 2. Tool Calls: the last rows, a block always among them. On an
    // observed task nothing is enforced, so a verdict reads "would ...".
    // Calls started and not finished show as running.
    // One row per call (see [`govrun_core::calls`]): a verdict row
    // stands for the call it decided, a call no verdict decided shows that
    // no rule did, and a started call with no finish is still running, or
    // cut off when the task ended. The count above is the same calls.
    let unfinished = if t.is_live() || t.is_elsewhere() {
        "running"
    } else {
        "not finished"
    };
    let calls: Vec<(String, &'static str, String, bool)> = govrun_core::calls(&t.events)
        .into_iter()
        .map(|c| {
            let word = if c.is_running() { unfinished } else { c.word };
            (c.tool, word, c.detail, c.image)
        })
        .collect();
    let ended = !(t.is_live() || t.is_elsewhere());
    // An empty state says what will appear, never `none`.
    let none = if !ended {
        COLUMN_EMPTY_CALLS.to_string()
    } else {
        format!("no calls {}", counter_word(t))
    };
    lines.push(clip_spans(
        vec![
            gov_label(&format!("Tool Calls ({})", t.call_rows()), p),
            Span::styled(
                if calls.is_empty() {
                    none
                } else {
                    String::new()
                },
                p.muted(),
            ),
        ],
        width,
    ));
    let mut shown: Vec<&(String, &'static str, String, bool)> =
        calls.iter().rev().take(2).collect();
    shown.reverse();
    if let Some(block) = calls.iter().rev().find(|c| c.1 == "block")
        && !shown.iter().any(|c| std::ptr::eq(*c, block))
    {
        shown.insert(0, block);
        shown.truncate(2);
    }
    for (tool, word, reason, image) in shown {
        let mut row = tool_call_row(tool, word, reason, observed, p);
        // An image the read put into the context: muted `img`.
        if *image {
            row.push(Span::styled(
                format!(" {}", govrun_tui::theme::image_tag(p.color())),
                p.muted(),
            ));
        }
        lines.push(clip_spans(row, width));
    }

    // 3. Egress.
    let blocked_style = if egress_blocked > 0 {
        p.warning()
    } else {
        p.muted()
    };
    // No destination rows: none recorded, said in words rather than a
    // zero.
    if egress.is_empty() {
        lines.push(clip_spans(
            vec![
                gov_label("Egress", p),
                Span::styled(EGRESS_NONE.to_string(), p.muted()),
            ],
            width,
        ));
    } else {
        lines.push(clip_spans(
            vec![
                gov_label(&format!("Egress ({})", egress.len()), p),
                Span::styled(
                    format!(
                        "{} reached · ",
                        plural(egress.len() as u32, "destination", "destinations")
                    ),
                    p.secondary(),
                ),
                Span::styled(format!("{egress_blocked} blocked"), blocked_style),
            ],
            width,
        ));
    }

    // 4. Approval Inbox: app asks and harness prompts. The app answers
    // asks; govrun shows them.
    // An answered ask (the native harness records the answer) is gone.
    let answered = t.ask == 0
        && t.events
            .iter()
            .any(|e| matches!(e.kind, EventKind::AskResolved { .. }));
    let ask = t
        .events
        .iter()
        .rev()
        .filter(|_| !answered)
        .find_map(|e| match &e.kind {
            EventKind::Verdict {
                tool,
                verdict: VerdictKind::Ask,
                rule,
                ..
            } => Some(format!(
                "{tool} · {} · {}",
                rule.clone()
                    .unwrap_or_else(|| "approval requested".to_string()),
                approve_where_now(t, connected)
            )),
            _ => None,
        });
    let prompt = t.waiting.as_ref().map(|l| format!("harness prompt: {l}"));
    let inbox = prompt.or(ask);
    if connected || inbox.is_some() {
        lines.push(clip_spans(
            vec![
                gov_label(&format!("Approval Inbox ({waiting})"), p),
                match inbox {
                    Some(text) => Span::styled(sanitize(&text), p.ask()),
                    None => Span::styled("nothing waiting".to_string(), p.muted()),
                },
            ],
            width,
        ));
    } else {
        lines.push(clip_spans(
            vec![
                gov_label("Session", p),
                Span::styled(t.id.to_string()[..8].to_string(), p.secondary()),
                Span::styled(
                    format!(" · {}", govrun_tui::brand::STANDALONE_RULES_DETECTION),
                    p.muted(),
                ),
            ],
            width,
        ));
    }
    lines
}

/// A section's labelled rule in the governance column: ` ─
/// Tool Calls ─────` across the column, muted, one column in like every
/// other column row.
pub fn column_rule(text: &str, width: usize, p: Palette) -> Line<'static> {
    let rule = govrun_tui::glyph("─", "-");
    let head = format!(" {rule} {} ", fit(text, width.saturating_sub(5)));
    let rest = width.saturating_sub(head.width());
    Line::styled(format!("{head}{}", rule.repeat(rest)), p.muted())
}

/// The governance column's header: `GOVERNANCE · <engine> · <agent>` on
/// one row, the name cut on a word boundary where it is too long.
#[cfg_attr(not(test), allow(dead_code))]
pub fn column_header(t: Option<&ViewTask>, width: usize, p: Palette) -> Vec<Line<'static>> {
    column_header_in(t, width, false, p)
}

/// [`column_header`] inside the column's frame (`framed`): the frame's
/// title says Governance, so the row is ` <engine> · <agent>` (nothing
/// without an agent) and the word never reads twice.
pub fn column_header_in(
    t: Option<&ViewTask>,
    width: usize,
    framed: bool,
    p: Palette,
) -> Vec<Line<'static>> {
    let mut spans = if framed {
        Vec::new()
    } else {
        vec![Span::styled(" Governance".to_string(), p.heading())]
    };
    let Some(t) = t else {
        // Framed, the row stays (empty) so nothing moves when a run
        // starts.
        return if framed {
            vec![Line::default()]
        } else {
            vec![clip_spans(spans, width)]
        };
    };
    // One row whatever the name's length: the name is cut on a word, and
    // the engine (the pane title has it) gives way when the whole name
    // would not fit beside it.
    let name = sanitize(&t.name);
    let head = Line::from(spans.clone()).width();
    let engine = engine_tab_word(t.engine).to_string();
    let with_engine = width.saturating_sub(head + 3 + engine.width() + 3 + 1);
    // The engine stays only while the whole name fits beside it.
    let keep_engine = with_engine >= name.width();
    if keep_engine {
        spans.push(Span::styled(if framed { " " } else { " · " }, p.muted()));
        spans.push(Span::styled(engine, p.engine(t.engine)));
    }
    let used = Line::from(spans.clone()).width() + 3;
    let room = width.saturating_sub(used + 1);
    if room >= 4 {
        let sep = if spans.is_empty() { " " } else { " · " };
        spans.push(Span::styled(sep, p.muted()));
        spans.push(Span::styled(fit(&name, room), p.secondary()));
    }
    vec![clip_spans(spans, width)]
}

/// The governance column's body for `t`, top to bottom in the app's
/// order: the summary, CONTEXT & COST (with the context window line),
/// TOOL CALLS (n) one call per row oldest first, as the transcript lists
/// them (a block's or an ask's reason on a muted row under it), EGRESS (n) and APPROVAL INBOX (k).
#[cfg_attr(not(test), allow(dead_code))]
pub fn column_lines(
    t: Option<&ViewTask>,
    connected: bool,
    width: usize,
    p: Palette,
) -> Vec<Line<'static>> {
    column_lines_at(t, connected, width, false, Wait::still(p), p)
}

/// [`column_lines`] for a task a tile shows (`titled`): the tile's title
/// already says the state word, so the column's own state row goes;
/// otherwise the row reads `state <word>`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn column_lines_with(
    t: Option<&ViewTask>,
    connected: bool,
    width: usize,
    titled: bool,
    p: Palette,
) -> Vec<Line<'static>> {
    column_lines_at(t, connected, width, titled, Wait::still(p), p)
}

/// [`column_lines_with`] on the app clock `wait`: the in-flight row (the
/// running tool call, or `thinking` under the calls while a model call is
/// out) is the rolling-dots line.
pub fn column_lines_at(
    t: Option<&ViewTask>,
    connected: bool,
    width: usize,
    titled: bool,
    wait: Wait,
    p: Palette,
) -> Vec<Line<'static>> {
    column_lines_marked(t, connected, width, titled, wait, ColumnMarks::default(), p)
}

/// How long a new column row keeps the accent before it settles to its
/// state colour: 400 ms at 12 ticks a second.
pub const ARRIVAL_TICKS: u32 = 5;

/// What the app's clock and keys add to the column: the call rows still
/// arriving (from an index on, drawn in the accent until they settle)
/// and the call row the column's focus is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ColumnMarks {
    /// Call rows from this index are arriving.
    pub arriving_from: Option<usize>,
    /// The call row the column's focus is on (`Tab`).
    pub focused: Option<usize>,
}

/// A row with the selection marker in its first column.
fn focus_row(l: Line<'static>, p: Palette) -> Line<'static> {
    let mut spans = l.spans;
    if let Some(first) = spans.first_mut()
        && first.content.starts_with(' ')
    {
        let rest = first.content[1..].to_string();
        let style = first.style;
        spans[0] = Span::styled(selected_marker(), p.accent());
        if !rest.is_empty() {
            spans.insert(1, Span::styled(rest, style));
        }
    }
    Line::from(spans)
}

/// [`column_lines_at`] with the arriving rows and the focused row marked.
pub fn column_lines_marked(
    t: Option<&ViewTask>,
    connected: bool,
    width: usize,
    titled: bool,
    wait: Wait,
    marks: ColumnMarks,
    p: Palette,
) -> Vec<Line<'static>> {
    let Some(t) = t else {
        // One muted sentence that says what will appear.
        return std::iter::once(Line::raw(""))
            .chain(
                wrap_words(COLUMN_EMPTY_NO_AGENT, width.saturating_sub(1))
                    .into_iter()
                    .map(|row| Line::styled(format!(" {row}"), p.muted())),
            )
            .collect();
    };
    let w = width.saturating_sub(1);
    let waiting = t.ask + u32::from(t.waiting.is_some());
    let enforce = enforcement_word(t);
    // The counts row right under the Warden's face line: no blank row.
    let mut lines = Vec::new();
    // The summary, then the zone chip on its own row.
    // The counter phrase and what waits on two lines: never cut at the
    // column's widths.
    // One row: `n recorded · n waiting · observed`.
    let mut parts: Vec<(String, Style)> = vec![(
        format!("{} {}", t.checked(), counter_word(t)),
        p.secondary(),
    )];
    let blocked_at = blocked_part(t, p).map(|(b, style)| {
        parts.push((b, style));
        parts.len() - 1
    });
    let floor_at = floor_part(t, p).map(|(fl, style)| {
        parts.push((fl, style));
        parts.len() - 1
    });
    let waiting_at = parts.len();
    parts.push((
        format!("{waiting} waiting"),
        if waiting > 0 { p.ask() } else { p.secondary() },
    ));
    let mode_at = parts.len();
    // The mode word as plain text, never a pill; the app's error stays
    // in the words (the rules' source is the line at the column's foot).
    let unchecked = t
        .events
        .iter()
        .any(|e| matches!(e.kind, EventKind::VerdictUnavailable { .. }));
    parts.push((
        if unchecked {
            governance_text(t)
        } else {
            govrun_tui::mode_display(enforce).to_string()
        },
        p.secondary(),
    ));
    // Narrow: the mode word goes first (the tile's border has it), then
    // the waiting count (the inbox and the header have it), then the
    // floor's and the policy's blocks.
    let mut drop = vec![mode_at, waiting_at];
    drop.extend(floor_at);
    drop.extend(blocked_at);
    let mut counts = vec![Span::raw(" ")];
    counts.extend(fit_parts(&parts, &drop, width.saturating_sub(1)));
    lines.push(clip_spans(counts, width));
    // More than one terminal shows this harness.
    if t.screens > 1 {
        lines.push(Line::styled(
            format!(" screens: {}", t.screens),
            p.secondary(),
        ));
    }
    // CONTEXT & COST. No model yet (the setup card is still choosing
    // one): no row for it, never a bare `-`. Each section opens on its
    // labelled rule; no blank rows between them.
    lines.push(column_rule("Context & Cost", width, p));
    if !t.model.trim().is_empty() {
        lines.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(fit(&sanitize(&t.model), w), p.text()),
        ]));
    }
    let stage = tile_state_word(t);
    // Spend, model calls and the state word each on a row of their own:
    // nothing in the column ends in `…` at its widths. An engine that
    // reports neither says so once; the native harness reports both, so
    // before its first call the column shows real zeros.
    if t.model_calls == 0 && !reports_spend(t) {
        for row in wrap_words(SPEND_NOT_REPORTED, w) {
            lines.push(Line::styled(format!(" {row}"), p.muted()));
        }
    } else {
        lines.push(Line::styled(
            format!(" {}", fit(&format!("spend {}", spend_text(t)), w)),
            p.spend(),
        ));
        lines.push(Line::styled(
            format!(
                " {}",
                fit(&plural(t.model_calls, "model call", "model calls"), w)
            ),
            p.secondary(),
        ));
        // What the harness's savers kept off the bill (its `Saved` rows).
        if let Some(l) = govrun_core::savings::SavingsLedger::from_events(&t.events).column_line() {
            lines.push(Line::styled(format!(" {}", fit(&l, w)), p.secondary()));
        }
    }
    // The state word, labelled; gone when the tile's title says it.
    if !titled {
        lines.push(Line::styled(
            format!(" {}", fit(&format!("state {stage}"), w)),
            state_style(t, &stage, p),
        ));
    }
    lines.extend(context_lines(t, w, p));
    // The sensors' checks, once one ran (they are not tool calls).
    let (checks, failed) = sensor_counts(t);
    if checks > 0 {
        lines.push(Line::styled(
            format!(
                " {}",
                fit(&format!("checks · {checks} run · {failed} failed"), w)
            ),
            p.secondary(),
        ));
    }
    // The safety floor's hits, each its own row: blocked in the danger
    // colour, asked in the warning colour.
    for r in t.floor_rows() {
        let style = if r.blocked() {
            p.fg(theme::DANGER)
        } else {
            p.warning()
        };
        lines.push(Line::styled(format!(" {}", fit(&r.text(), w)), style));
    }

    // TOOL CALLS in transcript order (oldest first, as the transcript and
    // the drawer list them), each as the transcript words it.
    let calls = column_call_rows(t);
    lines.push(column_rule(
        &format!("Tool Calls ({})", calls.len()),
        width,
        p,
    ));
    if calls.is_empty() {
        // Nothing to list: one dim line, no heading.
        let ended = !(t.is_live() || t.is_elsewhere());
        let empty = if ended {
            format!("no calls {}", counter_word(t))
        } else {
            COLUMN_EMPTY_CALLS.to_string()
        };
        lines.push(Line::styled(format!(" {}", fit(&empty, w)), p.muted()));
    }
    // The in-flight rows: each running call's own row (paired in order
    // with the calls in flight), and `thinking` under the calls while a
    // model call is out.
    // (The model call's dots live on the state row beside the visor.)
    let (_, running) = flights(t);
    let running_rows: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, r)| r.word == "running")
        .map(|(i, _)| i)
        .collect();
    // The newest rows pair with the newest calls when the counts differ.
    let skip = running.len().saturating_sub(running_rows.len());
    let offset = running_rows.len().saturating_sub(running.len());
    let since_of = |i: usize| {
        running_rows
            .iter()
            .position(|r| *r == i)
            .filter(|k| *k >= offset)
            .and_then(|k| running.get(k - offset + skip))
            .map(|f| f.since)
    };
    for (i, row) in calls.iter().enumerate() {
        // In flight: the same still row (`◦ … · running`), its time so
        // far where the duration goes (no dots of its own).
        let mut rows = match since_of(i) {
            Some(since) => {
                let mut r = row.clone();
                r.took = govrun_tui::elapsed_text(wait.elapsed(since));
                column_call_lines(&r, width, p)
            }
            None => column_call_lines(row, width, p),
        };
        // A new row arrives as it stays: no colour pulse.
        if marks.focused == Some(i) {
            rows[0] = focus_row(rows[0].clone(), p);
        }
        lines.extend(rows);
    }

    // EGRESS.
    let egress = t
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::NetworkDestination { .. }))
        .count();
    if egress == 0 {
        lines.push(column_rule("Egress", width, p));
        lines.push(Line::styled(format!(" {EGRESS_NONE}"), p.muted()));
    } else {
        lines.push(column_rule(&format!("Egress ({egress})"), width, p));
        lines.push(Line::styled(
            format!(
                " {} reached",
                plural(egress as u32, "destination", "destinations")
            ),
            p.secondary(),
        ));
    }

    // APPROVAL INBOX: what waits, then what was answered, newest first
    // (as the harness's drawer keeps it).
    let asks = inbox_asks(t);
    let answered: Vec<&InboxAsk> = asks.iter().filter(|a| a.answer.is_some()).collect();
    // The newest ask still open, while the counter says one waits.
    let ask = asks
        .iter()
        .rev()
        .find(|a| a.answer.is_none())
        .filter(|_| t.ask > 0)
        .map(InboxAsk::waiting_line);
    let open_at = asks
        .iter()
        .rev()
        .find(|a| a.answer.is_none())
        .map(|a| a.at.clone())
        .unwrap_or_default();
    let prompt = t.waiting.as_ref().map(|l| format!("harness prompt: {l}"));
    let open_scored = prompt.is_none()
        && ask.is_some()
        && asks
            .iter()
            .rev()
            .find(|a| a.answer.is_none())
            .is_some_and(|a| a.decision.is_some());
    let open = prompt.or(ask);
    lines.push(column_rule(
        &inbox_heading(waiting, answered.len()),
        width,
        p,
    ));
    if open.is_none() && answered.is_empty() {
        // Nothing waiting and nothing answered: one dim line.
        lines.push(Line::styled(" no approvals waiting", p.muted()));
    }
    if let Some(text) = open {
        // The whole line, wrapped to the column: a rule's text is never
        // cut to `every shell…`; the first row carries the time.
        let tag = p.decision_tag();
        let tag_w = if open_scored { 1 + tag.0.width() } else { 0 };
        let room = w
            .saturating_sub(stamp_cols(&open_at, width))
            .saturating_sub(tag_w);
        for (k, row) in wrap_words(&sanitize(&text), room).into_iter().enumerate() {
            let mut l = Line::styled(format!(" {row}"), p.ask());
            if k == 0 && open_scored {
                l.spans.push(Span::raw(" "));
                l.spans.push(Span::styled(tag.0, tag.1));
            }
            lines.push(if k == 0 {
                stamped(l, &open_at, width, p)
            } else {
                l
            });
        }
        if t.waiting.is_none() {
            for row in wrap_words(approve_where_now(t, connected), w) {
                lines.push(Line::styled(format!(" {row}"), p.muted()));
            }
        }
    }
    for a in answered.iter().rev() {
        let tag = p.decision_tag();
        let scored = a.decision.is_some();
        let tag_w = if scored { 1 + tag.0.width() } else { 0 };
        let room = w
            .saturating_sub(stamp_cols(&a.at, width))
            .saturating_sub(tag_w);
        for (k, row) in wrap_words(&sanitize(&a.answered_line()), room)
            .into_iter()
            .enumerate()
        {
            let mut l = Line::styled(format!(" {row}"), p.muted());
            if k == 0 && scored {
                l.spans.push(Span::raw(" "));
                l.spans.push(Span::styled(tag.0, tag.1));
            }
            lines.push(if k == 0 {
                stamped(l, &a.at, width, p)
            } else {
                l
            });
        }
    }
    // Standalone, once, at the bottom of the column.
    if !connected && asks.is_empty() && t.waiting.is_none() {
        for row in wrap_words(govrun_tui::brand::STANDALONE_RULES, w) {
            lines.push(Line::styled(format!(" {row}"), p.muted()));
        }
    }
    lines
        .into_iter()
        // A row's own style (a heading, a muted note) goes onto its spans,
        // which is all the clip keeps.
        .map(|l| {
            let base = l.style;
            let spans = l
                .spans
                .into_iter()
                .map(|mut sp| {
                    sp.style = base.patch(sp.style);
                    sp
                })
                .collect();
            clip_spans(spans, width)
        })
        .collect()
}

/// The rail's empty state: what will appear there, and the key.
pub const RAIL_EMPTY: &str = "agents appear here";

/// The column's empty states: one muted sentence each, saying what will
/// appear there, never `none`.
pub const COLUMN_EMPTY_NO_AGENT: &str = "calls appear here once an agent starts";
pub const COLUMN_EMPTY_CALLS: &str = "no tool calls yet";

/// True for an engine whose spend and model calls the audit reports (the
/// native harness records every model call), so a zero is a real zero.
pub fn reports_spend(t: &ViewTask) -> bool {
    t.engine == govrun_core::EngineId::Native
}

/// One TOOL CALLS row of the governance column, in the transcript's
/// words: `● bash · ls  recorded`, `◐ bash · ls  waiting for you`,
/// `✗ bash · ls  blocked · you` (or `blocked · rule 2`), `✗ read ·
/// main.rs  error`, `○ bash · ls  not run · interrupted` (an ask the
/// turn's stop closed).
#[derive(Debug, Clone, PartialEq)]
pub struct CallRow {
    pub glyph: &'static str,
    pub tool: String,
    /// The call's target: the command, or the path or pattern, relative to
    /// the agent's workspace.
    pub target: String,
    /// The word (and reason) that ends the row.
    pub word: String,
    pub tone: Tone,
    /// How long the call took, once it ended (`2.1 s`).
    pub took: Option<String>,
    /// An ask still open on a live task: the row carries its answer keys
    /// (`y allow  n block  a always`).
    pub keys: bool,
    /// When the call started, `HH:MM` local; empty when unknown.
    pub at: String,
    /// The decision model scored or answered its ask: the row carries the
    /// `d` tag after the verdict.
    pub scored: bool,
    /// The call put an image into the context: the muted `img` tag.
    pub image: bool,
}

/// The glyph of a call that ran (one glyph set with the
/// harness's transcript).
pub const GLYPH_RAN: &str = "●";
/// A call blocked or failed.
pub const GLYPH_BLOCKED: &str = "✗";
/// A call waiting for an answer, still running, or never run (it never
/// left the wait).
pub const GLYPH_WAITING: &str = "◦";

/// Event rows carry their `HH:MM` from this many columns;
/// narrower, the time is the first thing to go.
pub const STAMP_MIN_COLS: usize = 30;

/// `HH:MM` local for `at`.
pub fn stamp_text(at: chrono::DateTime<chrono::Utc>) -> String {
    at.with_timezone(&Local).format("%H:%M").to_string()
}

/// The columns a row gives its stamp `at` in a column `width` wide: the
/// stamp and two spaces, or none (no stamp, or under
/// [`STAMP_MIN_COLS`]).
pub fn stamp_cols(at: &str, width: usize) -> usize {
    if at.is_empty() || width < STAMP_MIN_COLS {
        0
    } else {
        at.width() + 2
    }
}

/// `line` with `at` right-aligned in the muted tone at `width` (see
/// [`stamp_cols`]); the line's own style moves onto its spans.
pub fn stamped(line: Line<'static>, at: &str, width: usize, p: Palette) -> Line<'static> {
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
    let used: usize = spans.iter().map(|x| x.content.width()).sum();
    let pad = width.saturating_sub(used + at.width()).max(2);
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(at.to_string(), p.muted()));
    Line::from(spans)
}

/// The answer keys an open ask's row carries, as every hint reads: `key
/// word`, two spaces between.
pub const ASK_KEYS: &str = "y allow  n block  a always";

/// A call's duration as its row says it: `0.4 s` and `2.1 s` under ten
/// seconds, whole seconds under a minute, then `1.2 min`.
pub fn call_took_text(d: chrono::Duration) -> String {
    govrun_tui::took_text(d.num_milliseconds().max(0) as u64)
}

/// What the audit says of one call beyond its verdict (see
/// [`call_facts`]).
struct CallFacts {
    /// The call's target: the command, or the path or pattern, relative
    /// to the agent's workspace.
    target: String,
    /// The finish's exit code.
    exit: Option<i32>,
    /// The finish's error marker: the tool returned an error (a read of
    /// a missing file), whatever the exit code says.
    error: Option<String>,
    /// How long the call took, start to finish, when both are recorded.
    took: Option<chrono::Duration>,
    /// When it started (else finished), as the column stamps it.
    at: Option<chrono::DateTime<chrono::Utc>>,
}

/// What the audit says of each call beyond its verdict: the target from
/// its start or finish, and the finish's exit code. Aligned with
/// [`govrun_core::calls`]: the k-th started call of a tool is its k-th
/// recorded start, the k-th finished call its k-th recorded finish.
fn call_facts(t: &ViewTask, calls: &[govrun_core::Call]) -> Vec<CallFacts> {
    use std::collections::HashMap;
    /// A recorded start: its summary and its subject (S2; empty in
    /// records written before it was added).
    type Start<'a> = (&'a str, &'a str, chrono::DateTime<chrono::Utc>);
    /// A recorded finish: its command, its first path, its exit code, its
    /// error marker (absent in records written before it was added).
    type Finish<'a> = (
        Option<&'a str>,
        Option<&'a str>,
        Option<i32>,
        Option<&'a str>,
        chrono::DateTime<chrono::Utc>,
    );
    let mut starts: HashMap<&str, Vec<Start<'_>>> = HashMap::new();
    let mut finishes: HashMap<&str, Vec<Finish<'_>>> = HashMap::new();
    for e in &t.events {
        match &e.kind {
            EventKind::TaskFinished { .. } => break,
            EventKind::ToolCallStarted {
                tool,
                summary,
                subject,
            } => {
                starts
                    .entry(tool)
                    .or_default()
                    .push((summary.as_str(), subject.as_str(), e.at));
            }
            EventKind::ToolCall {
                tool,
                command,
                paths,
                exit_code,
                error,
                ..
            } => finishes.entry(tool).or_default().push((
                command.as_deref(),
                paths.first().map(String::as_str),
                *exit_code,
                error.as_deref(),
                e.at,
            )),
            _ => {}
        }
    }
    let mut seen_start: HashMap<&str, usize> = HashMap::new();
    let mut seen_finish: HashMap<&str, usize> = HashMap::new();
    calls
        .iter()
        .map(|c| {
            let tool = c.tool.as_str();
            let start = c.started.then(|| {
                let k = seen_start.entry(tool).or_default();
                let s = starts.get(tool).and_then(|v| v.get(*k)).copied();
                *k += 1;
                s
            });
            let finish = c.finished.then(|| {
                let k = seen_finish.entry(tool).or_default();
                let f = finishes.get(tool).and_then(|v| v.get(*k)).copied();
                *k += 1;
                f
            });
            let finish = finish.flatten();
            let start = start.flatten();
            let took = match (start, finish) {
                (Some((_, _, from)), Some((.., to))) if to >= from => Some(to - from),
                _ => None,
            };
            let (command, path, exit, error) = finish
                .map(|(c, p, x, e, _)| (c, p, x, e))
                .unwrap_or((None, None, None, None));
            let (summary, subject) = start.map(|(s, j, _)| (s, j)).unwrap_or(("", ""));
            // The start's subject first (S2: the command, or the path or
            // pattern, as the transcript's row names it: `bash · ls`,
            // never the shape once the subject is there), then the
            // finish's command, then the start's own summary (already
            // relative: `read main.rs`), then the finish's first path,
            // then what the call folded in when nothing decided it.
            let target = Some(strip_tool_prefix(subject, tool))
                .filter(|s| !s.is_empty())
                .or_else(|| command.filter(|c| !c.trim().is_empty()).map(str::to_string))
                .or_else(|| Some(strip_tool_prefix(summary, tool)).filter(|s| !s.is_empty()))
                .or_else(|| path.map(|p| relative_target(p, &t.cwd)))
                .or_else(|| {
                    matches!(c.word, "none" | "recorded" | "running")
                        .then(|| relative_target(&c.detail, &t.cwd))
                })
                .unwrap_or_default();
            let at = start
                .map(|(.., at)| at)
                .or_else(|| finish.map(|(.., at)| at));
            CallFacts {
                target: relative_target(&target, &t.cwd),
                exit,
                error: error.map(str::to_string),
                took,
                at,
            }
        })
        .collect()
}

/// A start summary without its tool's own name in front (`read main.rs`
/// gives `main.rs`; `bash · read` gives `read`, the call's shape).
fn strip_tool_prefix(summary: &str, tool: &str) -> String {
    let s = summary.trim();
    let lower = s.to_ascii_lowercase();
    let tool = tool.to_ascii_lowercase();
    for sep in [" · ", " "] {
        let prefix = format!("{tool}{sep}");
        if lower.starts_with(&prefix) {
            return s[prefix.len()..].trim().to_string();
        }
    }
    s.to_string()
}

/// `target` with the agent's workspace folded away: a path under `cwd`
/// loses the prefix (`.` when it is the workspace itself), so the column
/// never shows an absolute path the transcript does not.
pub fn relative_target(target: &str, cwd: &std::path::Path) -> String {
    let cwd = cwd.display().to_string();
    if cwd.is_empty() || cwd == "/" {
        return target.to_string();
    }
    let with_sep = format!(
        "{}{}",
        cwd.trim_end_matches(['/', '\\']),
        std::path::MAIN_SEPARATOR
    );
    if target == cwd || target == with_sep.trim_end_matches(std::path::MAIN_SEPARATOR) {
        return ".".to_string();
    }
    if cfg!(windows) {
        return fold_either_separator(target, cwd.trim_end_matches(['/', '\\']));
    }
    target.replace(&with_sep, "")
}

/// [`relative_target`] on Windows, where `/` and `\` both separate: the
/// workspace prefix is found with either spelling of each separator, and
/// the rest of `target` keeps its own spelling.
fn fold_either_separator(target: &str, cwd: &str) -> String {
    let unify = |s: &str| s.replace('\\', "/");
    let (t, c) = (unify(target), unify(cwd));
    if t == c {
        return ".".to_string();
    }
    let prefix = format!("{c}/");
    let mut out = String::new();
    let mut at = 0;
    for (i, _) in t.match_indices(&prefix) {
        if i < at {
            continue;
        }
        out.push_str(&target[at..i]);
        at = i + prefix.len();
    }
    out.push_str(&target[at..]);
    out
}

/// `s` cut from the left to `width` columns, `…` first, so the end of a
/// path or a command stays readable.
pub fn fit_left(s: &str, width: usize) -> String {
    let s = sanitize(s);
    if s.width() <= width {
        return s;
    }
    if width == 0 {
        return String::new();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 0;
    for c in s.chars().rev() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        used += w;
        kept.push(c);
    }
    let mut out = String::from("…");
    out.extend(kept.iter().rev());
    out
}

/// The governance column's TOOL CALLS rows for `t`, oldest first (see
/// [`CallRow`]): one per call the audit lists, worded as the transcript
/// words it. A finished call whose exit code is not zero, or whose audit
/// row carries the tool's error (a read of a missing file, which has no
/// exit code), reads `error`; a blocked call names what blocked it
/// (`you`, or the rule);
/// an ask the turn's stop closed (its deny carries
/// [`govrun_core::INTERRUPTED_REASON`], and [`govrun_core::calls`] words
/// it [`govrun_core::NOT_RUN`]) reads `not run · interrupted`.
pub fn column_call_rows(t: &ViewTask) -> Vec<CallRow> {
    let observed = enforcement_word(t) == "observed";
    let ended = !(t.is_live() || t.is_elsewhere());
    let calls = govrun_core::calls(&t.events);
    let facts = call_facts(t, &calls);
    calls
        .iter()
        .zip(facts)
        .map(|(c, facts)| {
            let CallFacts {
                target,
                exit,
                error,
                took,
                at,
            } = facts;
            let reason = sanitize(&c.detail);
            let by = |r: &str| {
                let r = r
                    .trim_start_matches("would block")
                    .trim_start_matches(" · ");
                if r.trim().is_empty() {
                    String::new()
                } else if r.trim() == "user" {
                    " · you".to_string()
                } else if r.trim().starts_with("behaviour rule ") {
                    format!(" · {}", strip_rule_label(r.trim()))
                } else {
                    format!(" · {}", r.trim())
                }
            };
            // A call review held did not run and did not fail.
            let held = error.as_deref() == Some(govrun_core::HELD_REVIEW);
            let errored = exit.is_some_and(|e| e != 0) || (error.is_some() && !held);
            let (glyph, word, tone) = match c.word {
                "running" if ended => (GLYPH_WAITING, "not finished".to_string(), Tone::Neutral),
                "running" => (GLYPH_WAITING, "running".to_string(), Tone::Neutral),
                // The ask's rule, in its own words, is the reason under
                // the row.
                "ask" => {
                    let rule = strip_rule_label(reason.trim());
                    // No rule recorded: the detail is the call's own
                    // command, already on the row.
                    let own = rule == target || strip_tool_prefix(rule, &c.tool) == target;
                    let word = if rule.is_empty() || own {
                        "waiting for you".to_string()
                    } else {
                        format!("waiting for you · {rule}")
                    };
                    (GLYPH_WAITING, word, Tone::Ask)
                }
                // The turn was stopped while its ask was open: it never
                // ran, and nobody blocked it.
                w if w == govrun_core::NOT_RUN => (
                    GLYPH_WAITING,
                    format!("{w} · {}", govrun_core::INTERRUPTED_REASON),
                    Tone::Neutral,
                ),
                _ if held => (
                    GLYPH_WAITING,
                    govrun_core::HELD_REVIEW.to_string(),
                    Tone::Neutral,
                ),
                "block" if observed || reason.starts_with("would ") => {
                    (GLYPH_RAN, format!("would block{}", by(&reason)), Tone::Ask)
                }
                "block" => (GLYPH_BLOCKED, format!("blocked{}", by(&reason)), Tone::Deny),
                _ if errored => (GLYPH_BLOCKED, "error".to_string(), Tone::Deny),
                "unchecked" => (
                    GLYPH_RAN,
                    "unchecked (app error)".to_string(),
                    Tone::Neutral,
                ),
                "recorded" => (GLYPH_RAN, "recorded".to_string(), Tone::Neutral),
                "none" if observed => (GLYPH_RAN, "recorded".to_string(), Tone::Neutral),
                "none" => (GLYPH_RAN, "no rule".to_string(), Tone::Neutral),
                "allow" if observed => (
                    GLYPH_RAN,
                    format!("would allow{}", by(&reason)),
                    Tone::Neutral,
                ),
                "allow" => (GLYPH_RAN, format!("allowed{}", by(&reason)), Tone::Allow),
                other => (GLYPH_RAN, other.to_string(), Tone::Neutral),
            };
            // The keys answer through the native harness's own strip, so
            // only its open asks carry them.
            let keys =
                c.word == "ask" && !ended && !observed && t.engine == govrun_core::EngineId::Native;
            CallRow {
                glyph,
                tool: sanitize(&c.tool),
                target,
                word,
                tone,
                // Under a tenth of a second there is no time to tell
                // (the transcript's row says none either).
                took: took
                    .filter(|d| d.num_milliseconds() >= 100)
                    .map(call_took_text),
                keys,
                at: at.map(stamp_text).unwrap_or_default(),
                scored: c.scored,
                image: c.image,
            }
        })
        .collect()
}

/// A [`CallRow`] as column lines of at most `width` columns: the glyph,
/// `tool · target`, two spaces, the word. The target gives way first,
/// cut from the left with `…`; the word always stays. A reason that
/// would not fit beside the word (`blocked · <rule>`) goes on muted rows
/// under it instead, so no row ends in `…`.
pub fn column_call_lines(r: &CallRow, width: usize, p: Palette) -> Vec<Line<'static>> {
    let style = match r.tone {
        Tone::Neutral => p.muted(),
        Tone::Allow => p.allow(),
        Tone::Deny => p.deny(),
        Tone::Ask => p.ask(),
        Tone::Severity(s) => p.severity(s),
    };
    let glyph_style = match r.tone {
        Tone::Neutral => p.muted(),
        _ => style,
    };
    let head = format!(" {} {}", r.glyph, r.tool);
    // One grid with the transcript: `glyph tool · target ·
    // state`, the duration right-aligned, then the `HH:MM` stamp (from
    // [`STAMP_MIN_COLS`]). The row for `state` with `target` beside the
    // tool, and whether the target made it in: one that fits whole
    // always does (`ls` beside `not run · interrupted`), a longer one is
    // cut from the left where at least four columns are left for it.
    // The time gives way before the target would: a row too
    // narrow for both keeps what ran.
    let tag = p.decision_tag();
    let img = govrun_tui::theme::image_tag(p.color());
    let tag_w =
        if r.scored { 1 + tag.0.width() } else { 0 } + if r.image { 1 + img.width() } else { 0 };
    let state_w = r.word.split(" · ").next().unwrap_or("").width() + tag_w;
    let need = head.width() + 3 + state_w + 3 + sanitize(&r.target).width().min(4);
    let stamp_w = match stamp_cols(&r.at, width) {
        w if width.saturating_sub(w) < need && !r.target.is_empty() => 0,
        w => w,
    };
    let row_w = width.saturating_sub(stamp_w);
    // Each line with whether its target shows and its width before
    // clipping (a line wider than the row is cut).
    let line_for =
        |state: &str, target: &str, took: Option<&str>| -> (Line<'static>, bool, usize) {
            let took_w = took.map_or(0, |t| 2 + t.width());
            let fixed = head.width() + took_w + 3 + state.width() + tag_w;
            let room = row_w.saturating_sub(fixed + 3);
            let target = sanitize(target);
            let target = if target.is_empty() {
                String::new()
            } else if target.width() <= room {
                target
            } else if room < 4 {
                String::new()
            } else {
                fit_left(&target, room)
            };
            let shown = !target.is_empty();
            let mut spans = vec![
                Span::styled(format!(" {} ", r.glyph), glyph_style),
                Span::styled(r.tool.clone(), p.text()),
            ];
            if shown {
                spans.push(Span::styled(" · ".to_string(), p.muted()));
                spans.push(Span::styled(target, p.secondary()));
            }
            spans.push(Span::styled(" · ".to_string(), p.muted()));
            spans.push(Span::styled(state.to_string(), style));
            if r.scored {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(tag.0, tag.1));
            }
            if r.image {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(img, p.muted()));
            }
            if let Some(took) = took {
                let used: usize = spans.iter().map(|x| x.content.width()).sum();
                let pad = row_w.saturating_sub(used + took.width()).max(2);
                spans.push(Span::raw(" ".repeat(pad)));
                spans.push(Span::styled(took.to_string(), p.muted()));
            }
            let whole_w: usize = spans.iter().map(|x| x.content.width()).sum();
            (clip_spans(spans, row_w), shown, whole_w)
        };
    // Fits when nothing was cut: the uncut width, never a trailing glyph
    // (an ASCII cut mark reads like text).
    let fits = |whole_w: usize| whole_w <= row_w;
    let took = r.took.as_deref();
    let (state, reason) = match r.word.split_once(" · ") {
        Some((state, why)) => (state, Some(why)),
        None => (r.word.as_str(), None),
    };
    // A blocked or asked row carries its reason on the next line, one
    // sentence; any other reason stays inline where it fits.
    let below = reason.is_some() && matches!(r.tone, Tone::Deny | Tone::Ask);
    let stamp = |l: Line<'static>| {
        if stamp_w == 0 {
            l
        } else {
            stamped(l, &r.at, width, p)
        }
    };
    if !below {
        let (whole, with_target, whole_w) = line_for(&r.word, &r.target, took);
        if (with_target || r.target.is_empty()) && fits(whole_w) {
            return vec![stamp(whole)];
        }
        // The target before the duration: what ran says more than how
        // long it took.
        if took.is_some() {
            let (short, with_target, short_w) = line_for(&r.word, &r.target, None);
            if with_target && fits(short_w) {
                return vec![stamp(short)];
            }
        }
    }
    // The state alone with the target (the command stays: `✗ bash · ls
    // · not run`), the duration going first where the row is short.
    let (row, with_target, row_w_whole) = line_for(state, &r.target, took);
    let row = if fits(row_w_whole) && (with_target || r.target.is_empty()) {
        row
    } else {
        line_for(state, &r.target, None).0
    };
    let row = stamp(row);
    let mut lines = vec![row];
    if let Some(why) = reason {
        let sentence = if why.trim() == "you" {
            format!("{state} by you")
        } else {
            why.to_string()
        };
        for row in wrap_words(&sentence, width.saturating_sub(3)) {
            lines.push(Line::styled(format!("   {row}"), p.muted()));
        }
    }
    if r.keys {
        lines.push(key_hints_line("   ", ASK_KEYS, width, p));
    }
    lines
}

/// A hint row as every hint reads, `key word` pairs two spaces apart:
/// the key in the key style, its word muted.
pub fn key_hints_line(indent: &str, hints: &str, width: usize, p: Palette) -> Line<'static> {
    let mut spans = vec![Span::raw(indent.to_string())];
    for (i, pair) in hints.split("  ").enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        match pair.split_once(' ') {
            Some((key, word)) => {
                spans.push(Span::styled(key.to_string(), p.key()));
                spans.push(Span::styled(format!(" {word}"), p.muted()));
            }
            None => spans.push(Span::styled(pair.to_string(), p.key())),
        }
    }
    clip_spans(spans, width)
}

/// Draws the governance column: its header row fixed, the body scrolled
/// by the wheel. Returns how far the body can scroll.
fn draw_column(
    f: &mut Frame,
    app: &App,
    task: Option<&ViewTask>,
    area: Rect,
    p: Palette,
) -> (usize, usize) {
    let (lines, max, skip) = column_frame_lines(app, task, area, p);
    // No fill inside the light frame: the terminal's own background.
    f.render_widget(Paragraph::new(lines), area);
    (max, skip)
}

/// The column's lines inside its frame (`area`): the Warden's slot, the
/// engine and agent row, then the body scrolled; with how far it can
/// scroll and where it is.
pub fn column_frame_lines(
    app: &App,
    task: Option<&ViewTask>,
    area: Rect,
    p: Palette,
) -> (Vec<Line<'static>>, usize, usize) {
    let width = area.width as usize;
    // A tile's title names the state; the column repeats it only for a
    // task no tile shows.
    let titled = task.is_some_and(|t| app.visible_tiles().iter().any(|(_, id)| *id == Some(t.id)));
    let marks = task.map(|t| app.column_marks(t.id)).unwrap_or_default();
    let body = column_lines_marked(task, app.connected, width, titled, app.wait(), marks, p);
    // The Warden's one-row slot first: the same row whether or not an
    // agent runs or a reaction plays.
    let view = warden_view(app, task);
    let mut lines = warden_lines(&view, width, p);
    // No `GovRun harness · <repo>` row: it only names the focused task,
    // and only when more than one tile makes the name worth saying.
    if let Some(t) = task.filter(|_| app.visible_tiles().len() > 1) {
        lines.push(clip_spans(
            vec![
                Span::raw(" "),
                Span::styled(
                    fit(&sanitize(&t.name), width.saturating_sub(2)),
                    p.secondary(),
                ),
            ],
            width,
        ));
    }
    let rows = (area.height as usize).saturating_sub(lines.len());
    let max = body.len().saturating_sub(rows);
    // The focused row (the one carrying the marker) stays in the window.
    let focus_line = marks.focused.and_then(|_| {
        body.iter().position(|l| {
            l.spans
                .first()
                .is_some_and(|s| s.content == selected_marker())
        })
    });
    let skip = column_window(body.len(), rows, app.column_scroll, focus_line);
    lines.extend(body.into_iter().skip(skip).take(rows));
    if skip < max
        && let Some(last) = lines.last_mut()
    {
        *last = Line::styled(
            format!(
                " {} {} more · scroll",
                govrun_tui::glyph("…", "..."),
                max - skip
            ),
            p.muted(),
        );
    }
    (lines, max, skip)
}

/// The governance column's frame title.
pub use govrun_tui::brand::COLUMN_TITLE;

/// What the Warden shows for the inspected agent: its state, the tick its
/// frame is drawn at, and the state word beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WardenView {
    pub state: govrun_mascot::WardenState,
    pub tick: u32,
    pub word: String,
}

/// The Warden's state for `t`, from its recorded events only: a reaction
/// playing (block, flag, the user's answer), then its blink, an ask
/// pending, a model call out, a tool running, else idle; `no agent`
/// without one.
pub fn warden_view(app: &App, t: Option<&ViewTask>) -> WardenView {
    use govrun_mascot::WardenState as W;
    let tick = if app.reduced_motion { 0 } else { app.wait_tick };
    let Some(t) = t else {
        return WardenView {
            state: W::Idle,
            tick,
            word: "no agent".to_string(),
        };
    };
    let derived = warden_derived(t, app.wait());
    // A pending ask comes first: the user has to answer it.
    if derived.0 == W::Ask {
        return WardenView {
            state: derived.0,
            tick,
            word: derived.1,
        };
    }
    if let Some(r) = app.reactions.get(&t.id) {
        let dur = crate::app::reaction_ticks(r.state);
        let detail = sanitize(&r.detail);
        if app.wait_tick < r.at.saturating_add(dur) {
            let word = match r.state {
                W::Blocked if !detail.is_empty() => format!("blocked · {detail}"),
                W::Blocked => "blocked".to_string(),
                W::Flagged => "flagged".to_string(),
                W::Done => "done".to_string(),
                _ => derived.1.clone(),
            };
            return WardenView {
                state: r.state,
                tick: tick.saturating_sub(r.at),
                word,
            };
        }
    }
    WardenView {
        state: derived.0,
        tick,
        word: derived.1,
    }
}

/// The state a task is in by its audit alone, with its word.
fn warden_derived(t: &ViewTask, wait: Wait) -> (govrun_mascot::WardenState, String) {
    use govrun_mascot::WardenState as W;
    if !(t.is_live() || t.is_elsewhere()) {
        return (W::Idle, "idle".to_string());
    }
    if t.ask > 0 {
        let tool = t
            .events
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EventKind::Verdict {
                    verdict: VerdictKind::Ask,
                    tool,
                    ..
                } => Some(tool.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let word = if tool.is_empty() {
            "ask".to_string()
        } else {
            format!("ask · {}", sanitize(&tool))
        };
        return (W::Ask, word);
    }
    if let Some(command) = sensor_running(t) {
        let command = sanitize(command.trim());
        return (W::Sensor, format!("checking {command}"));
    }
    let (thinking, running) = flights(t);
    if let Some(since) = thinking {
        // The dots own thinking: `●◦· thinking · 4 s` (the dots lead it in
        // [`warden_lines`]).
        let word = match govrun_tui::elapsed_text(wait.elapsed(since)) {
            Some(e) => format!("thinking · {e}"),
            None => "thinking".to_string(),
        };
        return (W::Waiting, word);
    }
    if let Some(f) = running.last() {
        return (W::Tool, format!("running {}", sanitize(&f.tool)));
    }
    (W::Idle, "idle".to_string())
}

/// The sensor a task is running: the newest `sensor_started` with no
/// `sensor_finished` for its command after it.
pub fn sensor_running(t: &ViewTask) -> Option<&str> {
    let mut open: Vec<&str> = Vec::new();
    for e in &t.events {
        match &e.kind {
            EventKind::SensorStarted { command } => open.push(command),
            EventKind::SensorFinished { command, .. } => {
                if let Some(i) = open.iter().rposition(|c| *c == command.as_str()) {
                    open.remove(i);
                }
            }
            // A stop or a finish ends everything in flight.
            EventKind::Interrupted { .. } | EventKind::TaskFinished { .. } => open.clear(),
            _ => {}
        }
    }
    open.last().copied()
}

/// The checks a task's sensors ran, and how many failed.
pub fn sensor_counts(t: &ViewTask) -> (usize, usize) {
    t.events.iter().fold((0, 0), |(n, m), e| match &e.kind {
        EventKind::SensorFinished { ok, .. } => (n + 1, m + usize::from(!ok)),
        _ => (n, m),
    })
}

/// The Warden's slot: always ONE row, the 5-cell strip face then the state
/// word and its time (` ◌_◌  thinking · 3 s`, ` ◉_◉  idle`). The dots are
/// the tile's wait line's alone. The same row count in every state.
pub fn warden_lines(v: &WardenView, width: usize, p: Palette) -> Vec<Line<'static>> {
    // An ASCII terminal gets the plain `o_o` faces whatever the depth.
    let mode = match p.depth {
        _ if govrun_tui::ascii_terminal() => govrun_mascot::ColorMode::None,
        theme::Depth::None => govrun_mascot::ColorMode::None,
        theme::Depth::True => govrun_mascot::ColorMode::TrueColor,
        _ => govrun_mascot::ColorMode::Ansi256,
    };
    let frame = govrun_mascot::strip(v.state, govrun_tui::warden_tick(v.state, v.tick), mode);
    let word_w = width.saturating_sub(5 + 1);
    frame
        .rows
        .iter()
        .map(|row| {
            // The strip carries its own margins (` ◌_◌ `).
            let mut spans = ansi_spans(row, row, p);
            if word_w >= 4 && !v.word.is_empty() {
                spans.push(Span::raw(" "));
                // A long `waiting on <model> · 4 s` keeps the model and
                // the time before the words.
                let word = match v.word.strip_prefix("waiting on ") {
                    Some(rest) if v.word.width() > word_w => match rest.rsplit_once(" · ") {
                        // Narrower still: the state and the time.
                        Some((_, time)) if rest.width() > word_w => {
                            format!("waiting · {time}")
                        }
                        _ => rest.to_string(),
                    },
                    _ => v.word.clone(),
                };
                spans.push(Span::styled(fit(&word, word_w), p.secondary()));
            }
            clip_spans(spans, width)
        })
        .collect()
}

/// The column's first body line for `len` lines in `rows` rows scrolled
/// to `scroll`, moved so `focus` (a line index) is on screen and not
/// under the `… more` row that replaces the last one while more follow.
pub fn column_window(len: usize, rows: usize, scroll: usize, focus: Option<usize>) -> usize {
    let max = len.saturating_sub(rows);
    let mut skip = scroll.min(max);
    if let Some(at) = focus {
        if at < skip {
            skip = at;
        } else {
            // While lines follow below the window, its last row is the
            // `… more` row.
            let seen = |skip: usize| {
                if skip < max {
                    rows.saturating_sub(1)
                } else {
                    rows
                }
            };
            while skip < max && at >= skip + seen(skip) {
                skip += 1;
            }
        }
    }
    skip.min(max)
}

/// One TOOL CALLS row: a dot and the tool, then what decided it. A
/// recorded verdict shows as a pill (ALLOW green, BLOCK red, ASK amber) on
/// an enforced task, or as muted `would allow` / `would block` on an
/// observed one. A call no verdict decided (`none`) reads muted `no rule`
/// (enforced) or `recorded` (observed): govrun never shows an ALLOW
/// that is not in the audit. `running` and `not finished` are muted
/// markers for a call without a finish.
pub fn tool_call_row(
    tool: &str,
    word: &str,
    reason: &str,
    observed: bool,
    p: Palette,
) -> Vec<Span<'static>> {
    let muted = |text: &str| Span::styled(text.to_string(), p.muted());
    let (dot, chip) = match (word, observed) {
        ("running" | "not finished", _) => (p.muted(), muted(word)),
        // The app's rules did not load: the call ran unchecked.
        ("unchecked", _) => (
            p.muted(),
            Span::styled(p.chip("unchecked (app error)"), p.pill(theme::TEXT_MUTED)),
        ),
        ("none", false) => (p.muted(), muted("no rule")),
        // No verdict and no policy decided it: an observed call is only
        // recorded, never `would allow`.
        ("none", true) => (p.muted(), muted("recorded")),
        // The audit's explicit `recorded` row: observed, no rule decided.
        ("recorded", _) => (p.muted(), muted("recorded")),
        (w, true) => (
            p.muted(),
            Span::styled(p.chip(&format!("would {w}")), p.pill(theme::TEXT_MUTED)),
        ),
        ("block", false) => (
            p.deny(),
            Span::styled(p.chip("Block"), p.pill(theme::DANGER)),
        ),
        ("ask", false) => (p.ask(), Span::styled(p.chip("Ask"), p.pill(theme::WARNING))),
        (_, false) => (
            p.allow(),
            Span::styled(p.chip("Allow"), p.pill(theme::SUCCESS)),
        ),
    };
    vec![
        Span::raw("   "),
        Span::styled(govrun_tui::glyph("●", "*").to_string(), dot),
        Span::raw(" "),
        Span::styled(format!("{:<12}", fit(tool, 12)), p.text()),
        chip,
        Span::styled(format!("  {}", sanitize(reason)), p.secondary()),
    ]
}

/// The counter word for a task's zone: `checked` where the app is
/// consulted (enforced), `recorded` where govrun only records (observed).
pub fn counter_word(t: &ViewTask) -> &'static str {
    if enforcement_word(t) == "enforced" {
        "checked"
    } else {
        "recorded"
    }
}

/// The blocked count beside a call count: `M blocked` on an enforced
/// task (zero included); on an observed task, which cannot block,
/// `M would block` only when M > 0, else nothing.
pub fn blocked_part(t: &ViewTask, p: Palette) -> Option<(String, Style)> {
    if enforcement_word(t) == "observed" {
        return (t.deny > 0).then(|| (format!("{} would block", t.deny), p.muted()));
    }
    Some((
        format!("{} blocked", t.deny),
        if t.deny > 0 { p.deny() } else { p.secondary() },
    ))
}

/// The safety floor's blocks beside the blocked count, apart from the
/// policy's: `1 floor` in the danger colour, only when above zero.
pub fn floor_part(t: &ViewTask, p: Palette) -> Option<(String, Style)> {
    let n = t.floor_blocks();
    (n > 0).then(|| (format!("{n} floor"), p.fg(theme::DANGER)))
}

/// The one counter phrase used everywhere a task's calls are counted:
/// `N checked · M blocked` on an enforced task, `N recorded` on an
/// observed one (`N recorded · M would block` when M > 0).
pub fn counter_phrase(t: &ViewTask) -> String {
    let mut s = format!("{} {}", t.checked(), counter_word(t));
    if let Some((b, _)) = blocked_part(t, Palette::new(theme::Depth::None)) {
        s.push_str(" · ");
        s.push_str(&b);
    }
    if let Some((f, _)) = floor_part(t, Palette::new(theme::Depth::None)) {
        s.push_str(" · ");
        s.push_str(&f);
    }
    s
}

/// [`counter_phrase`] as spans, the blocked count red when above zero.
fn counter_spans(t: &ViewTask, p: Palette) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(
        format!("{} {}", t.checked(), counter_word(t)),
        p.secondary(),
    )];
    if let Some((b, style)) = blocked_part(t, p) {
        spans.push(Span::styled(" · ".to_string(), p.muted()));
        spans.push(Span::styled(b, style));
    }
    if let Some((f, style)) = floor_part(t, p) {
        spans.push(Span::styled(" · ".to_string(), p.muted()));
        spans.push(Span::styled(f, style));
    }
    spans
}

/// The zone at the right of a pane foot: the full `enforced` / `observed`
/// word, or the `enf` / `obs` chip when `short`.
fn zone_span(t: &ViewTask, short: bool, p: Palette) -> Span<'static> {
    let enforce = enforcement_word(t);
    if short {
        zone_chip(enforce, p)
    } else {
        Span::styled(
            govrun_tui::mode_display(enforce).to_string(),
            enforcement_style(enforce, p),
        )
    }
}

/// The pane's bottom strip, fitted to `width` (the columns between the
/// stage's corners): on the left the git text and the elapsed time
/// (`main* ↑1 · 3 min`), on the right the zone word (`enforced` /
/// `observed`). The folder, engine, state word and call count are the
/// rail's, the title's and the column's, so the border says none of them.
/// When space runs out the zone word shortens to its chip, then the git
/// text loses its marks, then goes; the time always stays.
pub fn pane_foot(
    t: &ViewTask,
    _cwd: &std::path::Path,
    branch: Option<&str>,
    width: usize,
    p: Palette,
) -> (Line<'static>, Line<'static>) {
    #[derive(Clone, Copy, PartialEq)]
    enum Zone {
        Full,
        Chip,
        Gone,
    }
    let elapsed = elapsed_text(t);
    let right_for = |zone: Zone| {
        let spans = match zone {
            Zone::Full => vec![Span::raw(" "), zone_span(t, false, p), Span::raw(" ")],
            // The chip carries its own padding.
            Zone::Chip => vec![zone_span(t, true, p), Span::raw(" ")],
            Zone::Gone => Vec::new(),
        };
        Line::from(spans)
    };
    // `<branch> · <elapsed>`: the folder, the engine and the state word
    // are the tile title's and the rail's; the time always stays.
    let left_for = |git: Option<u8>| {
        let mut spans = vec![Span::raw(" ")];
        if let (Some(level), Some(b)) = (git, branch) {
            spans.push(Span::styled(
                sanitize(&crate::git::git_text_at(b, level)),
                p.secondary(),
            ));
            spans.push(Span::styled(" · ".to_string(), p.muted()));
        }
        spans.push(Span::styled(elapsed.clone(), p.muted()));
        spans.push(Span::raw(" "));
        Line::from(spans)
    };
    let steps: [(Zone, Option<u8>); 6] = [
        (Zone::Full, Some(0)),
        (Zone::Chip, Some(0)),
        (Zone::Chip, Some(1)),
        (Zone::Chip, Some(2)),
        (Zone::Gone, Some(2)),
        (Zone::Gone, None),
    ];
    for (zone, git) in steps {
        let (left, right) = (left_for(git), right_for(zone));
        if left.width() + right.width() <= width {
            return (left, right);
        }
    }
    (clip_spans(left_for(None).spans, width), Line::default())
}

/// A folder as the pane foot names it: its path with the home folder as
/// `~`, sanitized.
#[cfg_attr(not(test), allow(dead_code))]
pub fn folder_text(cwd: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let shown = match home.as_deref().and_then(|h| cwd.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => cwd.display().to_string(),
    };
    sanitize(&shown)
}

/// The pane foot as one line of exactly `width` columns: the left part,
/// explicit spaces, then the right part. Painting the gap with spaces
/// keeps the border's `─` from showing through between the two, so twin
/// panes with labels of different lengths read the same.
pub fn pane_foot_line(
    t: &ViewTask,
    cwd: &std::path::Path,
    branch: Option<&str>,
    width: usize,
    p: Palette,
) -> Line<'static> {
    let (left, right) = pane_foot(t, cwd, branch, width, p);
    let gap = width.saturating_sub(left.width() + right.width());
    let mut spans = left.spans;
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(right.spans);
    clip_spans(spans, width)
}

/// The dim hint in a 2x2 grid's free quarter.
pub const FREE_QUARTER_HINT: &str = "s splits the next agent · n starts one";

/// Draws one frame, and records where everything clickable is.
pub fn draw(f: &mut Frame, app: &mut App) {
    // New call rows are marked arriving before they are first drawn.
    app.note_arrivals();
    app.note_ask_column();
    draw_all(f, app);
    // 16 colours: the bot's (and any) 256 or RGB colours to the nearest
    // system colour, in place.
    if app.palette.depth == theme::Depth::Ansi16 {
        let area = f.area();
        // The engines' own screens: what they draw (hidden text included)
        // is left as it is.
        let screens: Vec<Rect> = app
            .pane_rects
            .iter()
            .filter(|(i, _)| {
                app.tiles
                    .get(*i)
                    .copied()
                    .flatten()
                    .and_then(|id| app.tasks.iter().find(|t| t.id == id))
                    .is_some_and(|t| t.shows_screen())
            })
            .map(|(_, r)| *r)
            .collect();
        let buf = f.buffer_mut();
        let map = govrun_tui::to_system16;
        let (band, white) = (
            govrun_tui::theme::SYSTEM_BRIGHT_BLACK,
            govrun_tui::theme::SYSTEM_WHITE,
        );
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                let cell = &mut buf[(x, y)];
                cell.fg = map(cell.fg);
                cell.bg = map(cell.bg);
                // Muted text and the selection band are both bright black
                // here: govrun's text on the band reads in white instead.
                let engine = screens
                    .iter()
                    .any(|r| x >= r.left() && x < r.right() && y >= r.top() && y < r.bottom());
                if !engine && cell.fg == cell.bg && cell.fg == band {
                    cell.fg = white;
                }
            }
        }
    }
}

fn draw_all(f: &mut Frame, app: &mut App) {
    let area = f.area();
    app.cols = area.width;
    let Some(l) = layout::compute(area, app.layout_opts_at(area.width)) else {
        f.render_widget(
            Paragraph::new("terminal too small for the view (80x24)"),
            area,
        );
        app.hits = HitMap::default();
        return;
    };
    let p = app.palette;
    let order = app.order();
    let counts = Counts::of(app, &order);
    let mut hits = HitMap::default();
    let mut pane_rects = Vec::new();
    let mut card_max: Vec<(Uuid, usize)> = Vec::new();

    // govrun's chrome sits on the card background; each engine stage is
    // cleared back to the terminal's own background.
    // The terminal's own background is never painted; overlays, the form
    // and lists alone sit on the card colour.
    // The header says the product and its version only: the model and
    // the mode are the rail's, the tile's and the column's.
    let focus: Option<(&str, &str)> = None;
    let auto = false;
    // Collapsed governance: one right-aligned strip on this row (the
    // `N waiting` is in it, so the header's own pill steps aside).
    let strip = (l.column.is_none() && app.has_agent_pane() && !app.welcome_only()).then(|| {
        let task = app.inspected_task();
        governance_strip(app, task, l.header.width as usize, p)
    });
    f.render_widget(
        Paragraph::new(header_line_auto(
            &app.version,
            focus,
            auto,
            if strip.is_some() { 0 } else { counts.waiting },
            l.header.width as usize,
            p,
        )),
        l.header,
    );
    if let Some(line) = strip.filter(|s| s.width() > 0) {
        let w = (line.width() as u16).min(l.header.width);
        let r = Rect::new(l.header.right() - w, l.header.y, w, 1);
        f.render_widget(Clear, r);
        f.render_widget(Paragraph::new(line).style(p.header_bar()), r);
    }
    let rail_start = draw_rail(f, app, &order, &l, p, &mut hits);
    if let Some(r) = l.strip {
        let (line, tabs) = tab_strip(app, r.width as usize, p);
        f.render_widget(Paragraph::new(line), r);
        for (x, w, t) in tabs {
            hits.push(Rect::new(r.x + x, r.y, w, 1), t);
        }
    }
    let tiles = app.visible_tiles();
    // The form goes in the focused stage: as the home welcome panel when
    // the stage shows no agent, else as a modal card at its top over the
    // agent it shows.
    let mut form_at: Option<(Rect, bool)> = None;
    // The home screen's stage, for the RECENT list under its form.
    let mut home_stage: Option<Rect> = None;
    let zoom = app.zoom.then(|| (app.focus + 1, app.tiles.len()));
    for (k, (tile_idx, id)) in tiles.iter().enumerate() {
        let (Some(stage), Some(inner)) = (l.stages.get(k), l.pane_inner(k)) else {
            continue;
        };
        let focused = *tile_idx == app.focus;
        let live = id.is_some_and(|id| app.tasks.iter().any(|t| t.id == id));
        if focused && app.form.is_some() {
            form_at = Some((inner, !live));
        }
        let shown = if focused && app.form.is_some() && !live {
            None
        } else {
            *id
        };
        let stage_zoom = if focused { zoom } else { None };
        // The welcome stage alone in the workspace is sized to its
        // content; the rows under it list recent agents on the chrome.
        let home = focused && app.form.is_some() && !live && tiles.len() == 1;
        let (stage, inner) = if home {
            // The welcome panel gets the stage's height for its plan; the
            // RECENT list goes one row under the form's last row once the
            // form is drawn, so no blank band sits between them.
            // Rows kept for RECENT (its label, header and a row, and the
            // blank row over it) when there is history to list.
            let history = app
                .tasks
                .iter()
                .any(|t| matches!(t.state, TaskState::Finished { .. }));
            let reserve = if history { 4 } else { 0 };
            let h = welcome_stage_rows(app, stage.width.saturating_sub(2) as usize)
                .min(stage.height.saturating_sub(reserve).max(1));
            let small = Rect::new(stage.x, stage.y, stage.width, h);
            // No card border and no title above the wordmark: the welcome
            // panel sits on the workspace, the form fields keep their boxes.
            let small_inner = Rect::new(small.x + 1, small.y, small.width.saturating_sub(2), h);
            home_stage = Some(*stage);
            form_at = Some((small_inner, true));
            (small, small_inner)
        } else {
            (*stage, inner)
        };
        let hovered = app.hover == Some(Target::Pane(*tile_idx));
        if let Some((id, max)) = draw_stage(
            f,
            app,
            stage,
            inner,
            l.bare || home,
            shown,
            focused,
            hovered,
            stage_zoom,
        ) {
            card_max.push((id, max));
        }
        hits.push(stage, Target::Pane(*tile_idx));
        pane_rects.push((*tile_idx, inner));
    }
    // Three tiles in a 2x2 grid: the free quarter says how to fill it.
    if tiles.len() == 3
        && l.panes.len() == 3
        && l.panes[1].x > l.panes[0].x
        && l.panes[2].y > l.panes[0].y
    {
        let free = Rect::new(
            l.panes[1].x,
            l.panes[2].y,
            l.panes[1].width,
            l.panes[2].height,
        );
        let mid = free.y + free.height / 2;
        f.render_widget(
            Paragraph::new(Line::styled(
                fit(FREE_QUARTER_HINT, free.width as usize),
                p.muted(),
            ))
            .alignment(Alignment::Center),
            Rect::new(free.x, mid, free.width, 1),
        );
    }
    let mut watch_max = 0;
    if let Some(r) = l.inspector {
        // Under the welcome stage the inspector is the form's own: empty,
        // never the data of a task the stage does not show.
        let welcome = form_at.is_some_and(|(_, w)| w);
        let task = if welcome { None } else { app.inspected_task() };
        watch_max = draw_inspector(
            f,
            app,
            task,
            r,
            l.inspector_collapsed(),
            l.governance_narrow(),
            p,
        );
        let watch =
            app.inspector_tab(area.width) == InspectorTab::Watch && !l.inspector_collapsed();
        hits.push(
            r,
            if watch {
                Target::Watch
            } else {
                Target::Inspector
            },
        );
    }
    let mut column_max = 0;
    let mut column_skip = None;
    // `Tab` gives the keys only to a column on screen; a resize (or `g`)
    // that takes the column away takes its focus with it.
    app.column_drawn = l.column.is_some();
    if !app.column_drawn {
        app.column_row = None;
    }
    if let Some(r) = l.column {
        let welcome = form_at.is_some_and(|(_, w)| w);
        let task = if welcome { None } else { app.inspected_task() };
        // A light frame titled Governance; the header inside then names
        // the engine and the agent only.
        let inner = light_frame(f, r, COLUMN_TITLE, true, p);
        let (max, skip) = draw_column(f, app, task, inner, p);
        column_max = max;
        column_skip = Some(skip);
        hits.push(r, Target::Column);
    }
    draw_rules(f, app, &l, p, &mut hits);
    let (footer, chips) = footer_parts(app, l.footer.width as usize);
    f.render_widget(Paragraph::new(footer), l.footer);
    for (x, w, k) in chips {
        hits.push(
            Rect::new(l.footer.x + x, l.footer.y, w, 1),
            Target::Footer(k),
        );
    }
    if app.form.is_some() {
        let at = form_at.unwrap_or_else(|| (l.pane_inner(0).unwrap_or(l.panes[0]), false));
        // The panes' whole area, for a boxed form too tall for its pane.
        let room = l.panes.iter().skip(1).fold(l.panes[0], |a, b| a.union(*b));
        let bottom = draw_form(f, app, at.0, at.1, room, &mut hits);
        // The home screen's RECENT list, one blank row under the form.
        if let (Some(stage), Some(bottom)) = (home_stage, bottom) {
            let top = bottom + 1;
            if stage.bottom() >= top + 3 {
                let below = Rect::new(stage.x, top, stage.width, stage.bottom() - top);
                f.render_widget(
                    Paragraph::new(recent_lines(
                        app,
                        below.width as usize,
                        below.height as usize,
                        p,
                    )),
                    below,
                );
            }
        }
    }
    if app.help_open {
        let max = draw_help(f, app, area);
        app.help_scroll = app.help_scroll.min(max);
        hits.push(area, Target::Help);
    }
    app.hits = hits;
    app.pane_rects = pane_rects;
    app.rail_start = rail_start;
    app.watch_scroll = app.watch_scroll.min(watch_max);
    app.column_scroll = column_skip.unwrap_or(app.column_scroll).min(column_max);
    for (id, max) in card_max {
        if let Some(s) = app.card_scroll.get_mut(&id) {
            *s = (*s).min(max);
        }
    }
}

/// The tab strip over the panes: one tab per tiled pane, `<glyph>
/// <name>` (the focused one underlined in the accent), then a muted
/// `+ new`. Returns the line and each tab's column, width and target.
pub fn tab_strip(app: &App, width: usize, p: Palette) -> (Line<'static>, Vec<(u16, u16, Target)>) {
    let new_label = " + new ";
    let hidden_n = app
        .tasks
        .iter()
        .filter(|t| t.is_live() && !app.tiles.contains(&Some(t.id)))
        .count();
    let n = (app.tiles.len() + hidden_n).max(1);
    // Room for each tab's name: the strip less `+ new`, the gaps and each
    // tab's glyph and padding.
    let room = width.saturating_sub(new_label.width() + n * 5);
    let name_w = (room / n).max(4);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut tabs = Vec::new();
    let mut x: u16 = 0;
    // One tab per agent a tile shows or that runs here untiled, in rail
    // order always (tiles keep their places; the strip follows the rail).
    for i in app.order() {
        let t = &app.tasks[i];
        let tile = app.tiles.iter().position(|id| *id == Some(t.id));
        let (target, tab) = match tile {
            Some(i) => {
                let focused = i == app.focus;
                let name_style = if focused {
                    p.underlined_accent(p.text().add_modifier(Modifier::BOLD))
                } else {
                    p.secondary()
                };
                (
                    Target::Tab(i),
                    vec![
                        Span::raw(" "),
                        glyph_span(t, p),
                        Span::raw(" "),
                        Span::styled(fit(&t.name, name_w), name_style),
                        Span::raw(" "),
                    ],
                )
            }
            None if t.is_live() => (
                Target::HiddenTab(t.id),
                // Dimmed: no tile shows it, and a click brings it into the
                // focused one.
                vec![
                    Span::raw(" "),
                    Span::styled(glyph_in(t, p).to_string(), p.muted()),
                    Span::raw(" "),
                    Span::styled(fit(&t.name, name_w), p.muted()),
                    Span::raw(" "),
                ],
            ),
            None => continue,
        };
        // The rail (this strip) has the keys: its focused chip is
        // highlighted like the selected card in the full rail. Typing
        // into the agent, the underline alone marks it.
        let selected =
            matches!(target, Target::Tab(i) if i == app.focus) && !app.typing && app.form.is_none();
        let bg = if app.hover == Some(target) {
            p.hover()
        } else if selected {
            p.selected_card()
        } else {
            Style::default()
        };
        let w = Line::from(tab.clone()).width() as u16;
        for mut s in tab {
            s.style = bg.patch(s.style);
            spans.push(s);
        }
        tabs.push((x, w, target));
        x += w;
        spans.push(Span::raw(" "));
        x += 1;
    }
    let bg = if app.hover == Some(Target::NewTab) {
        p.hover()
    } else {
        Style::default()
    };
    spans.push(Span::styled(new_label, bg.patch(p.muted())));
    tabs.push((x, new_label.width() as u16, Target::NewTab));
    (clip_spans(spans, width), tabs)
}

/// The welcome stage's height at its inner `width`, including wrapped
/// brand and first-run lines so RECENT starts directly after the form.
pub fn welcome_stage_rows(app: &App, width: usize) -> u16 {
    let (_, brand) = launcher_brand_layout(&app.version, width, app.palette);
    let first_run = if app.tasks.is_empty() {
        first_run_lines(width.saturating_sub(1)).len()
    } else {
        0
    };
    let plan = WelcomePlan {
        banner: true,
        gaps: true,
    };
    u16::try_from(plan.rows(brand.len(), first_run)).unwrap_or(u16::MAX)
}

/// The mark after a Recent entry whose session is open in another window.
const OPEN_MARK: &str = "· open";

/// The RECENT list under a sized welcome stage: the latest finished
/// agents, one line each (state glyph, name, engine, model, state word,
/// duration, start time), at most `rows` lines including the label.
pub fn recent_lines(app: &App, width: usize, rows: usize, p: Palette) -> Vec<Line<'static>> {
    let history: Vec<&ViewTask> = app
        .order()
        .into_iter()
        .map(|i| &app.tasks[i])
        .filter(|t| matches!(t.state, TaskState::Finished { .. }))
        .take(rows.saturating_sub(2))
        .collect();
    if history.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![section_label("Recent", width, p), recent_header(width, p)];
    for t in history {
        let word = state_word(t);
        let started = t
            .started_at
            .map(|a| a.with_timezone(&Local).format("%H:%M").to_string())
            .unwrap_or_default();
        let model = if t.model.is_empty() { "-" } else { &t.model };
        // A session open in a harness window: `r` attaches to it.
        let (state_span, open_span) = if app.session_is_open(t) {
            let w = fit(&word, 8);
            let pad = 16usize.saturating_sub(w.width() + 1 + OPEN_MARK.width());
            (
                Span::styled(format!("{w} "), state_style(t, &word, p)),
                Span::styled(format!("{OPEN_MARK}{}", " ".repeat(pad)), p.muted()),
            )
        } else {
            (
                Span::styled(format!("{word:<16}"), state_style(t, &word, p)),
                Span::raw(""),
            )
        };
        lines.push(clip_spans(
            vec![
                Span::raw(" "),
                Span::styled(format!("{} ", glyph_in(t, p)), glyph_style(t, p)),
                Span::styled(format!("{:<20}", fit(&t.name, 19)), p.text()),
                Span::styled(
                    format!("{:<12}", engine_short_word(t.engine)),
                    p.engine(t.engine),
                ),
                Span::styled(format!("{:<20}", fit(model, 19)), p.secondary()),
                state_span,
                open_span,
                Span::styled(format!("{:<9}", elapsed_text(t)), p.muted()),
                Span::styled(started, p.muted()),
            ],
            width,
        ));
    }
    lines
}

/// The RECENT table's header row, in the watch table's style, its columns
/// over the rows' columns.
pub fn recent_header(width: usize, p: Palette) -> Line<'static> {
    let text = format!(
        "   {:<20}{:<12}{:<20}{:<16}{:<9}{}",
        "Agent", "Engine", "Model", "State", "Duration", "Started"
    );
    pad_line(
        clip_spans(vec![Span::raw(text)], width),
        width,
        p.table_head().add_modifier(Modifier::BOLD),
    )
}

/// Draws the rail and records its click targets; returns its first shown
/// line and the largest it can scroll to.
fn draw_rail(
    f: &mut Frame,
    app: &App,
    order: &[usize],
    l: &ViewLayout,
    p: Palette,
    hits: &mut HitMap,
) -> (usize, usize) {
    let width = l.rail.width as usize;
    if width == 0 {
        return (0, 0);
    }
    if l.rail.width <= layout::RAIL_WIDTH_SLIM {
        return draw_slim_rail(f, app, order, l, p, hits);
    }
    // A light frame around the rail (none on the bare layout); the cards
    // and the hit rows sit inside it.
    hits.push(l.rail, Target::Rail);
    let area = light_frame(f, l.rail, " Agents ", !l.bare, p);
    let width = area.width as usize;
    // The glyph legend lives in `?`, not on the rail. A rail of 8 rows
    // or more keeps its last row for the `› new terminal` drop target.
    let target = drop_target_shown(area.height);
    let height = area.height as usize - usize::from(target);
    if target {
        let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        let over = matches!(
            app.drag,
            Some(crate::app::Drag::Dragging {
                over: Some(Target::NewTerminal),
                ..
            })
        );
        let style = if over {
            p.selected_card()
                .patch(p.text())
                .add_modifier(Modifier::BOLD)
        } else if app.drag.and_then(|d| d.dragging()).is_some() {
            p.accent()
        } else {
            p.muted()
        };
        f.render_widget(
            Paragraph::new(clip_spans(
                vec![Span::styled(
                    format!(" {}", govrun_tui::glyph(DROP_TARGET, "> new terminal")),
                    style,
                )],
                width,
            )),
            row,
        );
        hits.push(row, Target::NewTerminal);
    }
    let b = rail_block_full(app, order, width, app.history_expanded(), p);
    let targets = b.targets.clone();
    let words = b.words.clone();
    let (shown, start, max) = rail_window_at(
        b.lines,
        b.selected_at,
        &b.starts,
        height,
        width,
        app.rail_scroll,
        p,
    );
    for (row, t) in targets.iter().skip(start).take(height).enumerate() {
        if let Some(t) = t {
            hits.push(Rect::new(area.x, area.y + row as u16, area.width, 1), *t);
        }
    }
    // The engine words on the `run another engine` line, over the line.
    for (line, x, w, t) in &words {
        if *line >= start && *line < start + height && *x + *w <= area.width {
            hits.push(
                Rect::new(area.x + x, area.y + (*line - start) as u16, *w, 1),
                *t,
            );
        }
    }
    f.render_widget(
        Paragraph::new(shown),
        Rect::new(area.x, area.y, area.width, height as u16),
    );
    (start, max)
}

/// Draws a light rounded frame titled `title` around `area` when `on` and
/// the inside keeps at least three columns and one row; returns the
/// inside, or `area` itself when no frame is drawn. The rail and the
/// column never take focus styling: the frame is always the light border.
fn light_frame(f: &mut Frame, area: Rect, title: &str, on: bool, p: Palette) -> Rect {
    if !on || area.width < 5 || area.height < 3 {
        return area;
    }
    let block = govrun_tui::rounded(Block::default().borders(Borders::ALL))
        .border_style(p.fg(theme::BORDER_LIGHT))
        .title(Span::styled(title.to_string(), p.secondary()));
    let inner = block.inner(area);
    f.render_widget(block, area);
    inner
}

/// The glyph a rule shows under the pointer or while dragged: the column
/// rule, in the accent tone, so it reads as something to drag.
pub const RULE_GLYPH: &str = "│";

/// The two rules the mouse resizes: the rail's right edge (its frame's
/// border and the gutter after it) and the governance column's left edge
/// (the gutter before it and its frame's border). Nothing is drawn until
/// the pointer is on one or a drag holds it: then its gutter is
/// [`RULE_GLYPH`] in the accent tone.
fn draw_rules(f: &mut Frame, app: &App, l: &ViewLayout, p: Palette, hits: &mut HitMap) {
    let held = app.drag.and_then(|d| d.rule());
    let mut rule = |r: Rect, gutter_x: u16, t: Target, which: crate::app::Rule| {
        hits.push(r, t);
        if app.hover == Some(t) || held == Some(which) {
            let g = Rect::new(gutter_x, r.y, 1, r.height);
            let lines: Vec<Line> = (0..g.height)
                .map(|_| Line::from(Span::styled(govrun_tui::glyph(RULE_GLYPH, "|"), p.accent())))
                .collect();
            f.render_widget(Paragraph::new(lines), g);
        }
    };
    if !l.bare && l.rail.width > layout::RAIL_WIDTH_SLIM && l.separator.width > 0 {
        let x = l.rail.right() - 1;
        rule(
            Rect::new(x, l.rail.y, 2, l.rail.height),
            l.separator.x,
            Target::RailRule,
            crate::app::Rule::Rail,
        );
    }
    if let Some(c) = l.column
        && c.x > 0
    {
        rule(
            Rect::new(c.x - 1, c.y, 2, c.height),
            c.x - 1,
            Target::ColumnRule,
            crate::app::Rule::Column,
        );
    }
}

/// The form's where row once Ctrl-T chose a window.
pub const FORM_WINDOW: &str = "in a new terminal window";

/// The form's where row by default: a tile in this view.
pub const FORM_HERE: &str = "here (tile)";

/// The rail's drop target: a card dropped here opens in a new terminal
/// window.
pub const DROP_TARGET: &str = "› new terminal";

/// True when a rail of `rows` keeps its last row for [`DROP_TARGET`].
pub fn drop_target_shown(rows: u16) -> bool {
    rows >= 8
}

/// The slim rail beside a lone native-harness tile: one state glyph per
/// running agent, each a click target like its card.
fn draw_slim_rail(
    f: &mut Frame,
    app: &App,
    order: &[usize],
    l: &ViewLayout,
    p: Palette,
    hits: &mut HitMap,
) -> (usize, usize) {
    hits.push(l.rail, Target::Rail);
    // Framed only where the inside keeps three columns (never at the slim
    // width itself), and never on the bare layout.
    let area = light_frame(f, l.rail, "", !l.bare, p);
    let mut lines = Vec::new();
    for &i in order {
        let t = &app.tasks[i];
        if !(t.is_live() || t.is_elsewhere()) {
            continue;
        }
        let row = lines.len() as u16;
        if row >= area.height {
            break;
        }
        lines.push(Line::from(vec![Span::raw(" "), glyph_span(t, p)]));
        hits.push(
            Rect::new(area.x, area.y + row, area.width, 1),
            Target::RailCard(t.id),
        );
    }
    f.render_widget(Paragraph::new(lines), area);
    (0, 0)
}

/// The rail lines that fit `height` rows: scrolled so the selected card
/// (and its section label) is on screen, padded to the full height. When
/// cards lie below the window, the last row says `… N more` (j/k scrolls
/// the selection to them).
#[cfg_attr(not(test), allow(dead_code))]
pub fn rail_window(
    lines: Vec<Line<'static>>,
    selected_at: Option<usize>,
    starts: &[usize],
    height: usize,
    width: usize,
    p: Palette,
) -> Vec<Line<'static>> {
    rail_window_at(lines, selected_at, starts, height, width, None, p).0
}

/// [`rail_window`] from line `scroll` when the wheel set one; returns the
/// lines, the first line shown and the largest first line.
pub fn rail_window_at(
    lines: Vec<Line<'static>>,
    selected_at: Option<usize>,
    starts: &[usize],
    height: usize,
    width: usize,
    scroll: Option<usize>,
    p: Palette,
) -> (Vec<Line<'static>>, usize, usize) {
    let max = lines.len().saturating_sub(height);
    let start = match (scroll, selected_at) {
        (Some(s), _) => s.min(max),
        (None, Some(at)) if at + 3 > height => at + 3 - height,
        _ => 0,
    };
    let start = start.min(lines.len().saturating_sub(1));
    let end = start + height;
    let below = starts.iter().filter(|&&s| s + 1 >= end).count();
    let mut shown: Vec<Line> = lines.into_iter().skip(start).take(height).collect();
    if below > 0 && !shown.is_empty() {
        let text = if width <= layout::RAIL_WIDTH_COMPACT as usize {
            format!(" … {below} more · j/k")
        } else {
            format!(" … {below} more (j/k or scroll)")
        };
        let last = shown.len() - 1;
        shown[last] = clip_spans(vec![Span::styled(text, p.muted())], width);
    }
    while shown.len() < height {
        shown.push(Line::raw(""));
    }
    (shown, start, max)
}

/// A label/value line for the summary pane.
fn kv(label: &str, value: Vec<Span<'static>>, p: Palette) -> Line<'static> {
    let mut spans = vec![Span::styled(format!(" {label:<12} "), p.secondary())];
    spans.extend(value);
    Line::from(spans)
}

use govrun_tui::SHELL_TOOLS;

/// The files value: `N changed` from recorded change sets, or `not
/// tracked` whenever `govrun summary` says so (nothing was recorded and a
/// shell tool ran: its changes cannot be attributed).
pub fn files_text(t: &ViewTask) -> String {
    let files = t
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ChangeSet { files } => Some(files.len()),
            _ => None,
        })
        .sum::<usize>();
    let shell = t.events.iter().any(|e| match &e.kind {
        EventKind::ToolCall { tool, .. } | EventKind::ToolCallStarted { tool, .. } => {
            SHELL_TOOLS.contains(&tool.as_str())
        }
        _ => false,
    });
    // The same test as `govrun summary`: never a count it would not give.
    if govrun_tui::files_not_tracked(&t.events) || (files == 0 && shell) {
        "not tracked".to_string()
    } else {
        format!("{files} changed")
    }
}

/// The finished card's TOOLS value: every call, then the verdicts
/// (`no verdicts` when none was recorded), then the flags:
/// `1 call · no verdicts · ⚑ –`, `3 calls · ✓ 2 ✗ 1 ? 0 · ⚑ –`. An
/// observed task blocks nothing: its denies read `M would block`.
pub fn tools_row(t: &ViewTask, p: Palette) -> Vec<Span<'static>> {
    let mut spans = counter_spans(t, p);
    if let Some((text, style)) = flag_part(t, false, p) {
        spans.push(Span::styled(" · ".to_string(), p.muted()));
        spans.push(Span::styled(text, style));
    }
    spans
}

/// What a tile without a live terminal shows: for a finished native
/// harness task with a session log, its conversation (read-only, the
/// resume keys under it); else the summary, with a dim line saying no
/// history was recorded when the task has finished. The answer wraps to
/// `width` (the tile's), its wrapped rows hanging under their list item.
pub fn tile_lines(t: &ViewTask, width: usize, p: Palette) -> Vec<Line<'static>> {
    let finished = !t.is_live() && !t.is_elsewhere();
    let native = t.engine == govrun_core::EngineId::Native;
    let rows = (finished && native)
        .then(|| crate::history::history(&t.cwd, t.id))
        .flatten();
    match rows {
        Some(rows) if !rows.is_empty() => {
            let mut out: Vec<Line<'static>> = vec![Line::raw("")];
            let mut answer: Vec<&str> = Vec::new();
            for r in rows.iter() {
                // The model's words draw their markdown (headings, bold,
                // bullets, code); a run of answer lines renders as one.
                if let crate::history::Row::Assistant(s) = r {
                    answer.push(s);
                    continue;
                }
                flush_answer(&mut answer, &mut out, width, p);
                out.push(match r {
                    crate::history::Row::User(s) => {
                        Line::styled(format!(" {} {s}", govrun_tui::glyph("›", ">")), p.text())
                    }
                    crate::history::Row::Assistant(_) => continue,
                    crate::history::Row::Tool(s) => Line::styled(
                        format!("   {} {s}", govrun_tui::glyph("▸", ">")),
                        p.secondary(),
                    ),
                    crate::history::Row::Note(s) => Line::styled(format!("   {s}"), p.muted()),
                });
            }
            flush_answer(&mut answer, &mut out, width, p);
            out.push(Line::raw(""));
            out.push(Line::styled(
                format!(" {}", crate::history::FINISHED_ROW),
                p.muted(),
            ));
            out
        }
        _ => {
            let mut out = summary_lines(t, true, p);
            if finished {
                out.push(Line::raw(""));
                out.push(Line::styled(
                    format!(" {}", crate::history::NO_HISTORY),
                    p.muted(),
                ));
            }
            out
        }
    }
}

/// The model's answer lines drawn as markdown, indented three columns.
fn flush_answer(answer: &mut Vec<&str>, out: &mut Vec<Line<'static>>, width: usize, p: Palette) {
    if answer.is_empty() {
        return;
    }
    let styles = govrun_tui::markdown::Styles {
        text: p.text(),
        secondary: p.secondary(),
        muted: p.muted(),
    };
    for l in govrun_tui::markdown::render(&answer.join("\n"), width.saturating_sub(3), &styles) {
        let mut spans = vec![Span::raw("   ")];
        spans.extend(l.spans);
        out.push(Line::from(spans));
    }
    answer.clear();
}

/// The summary shown in a pane whose agent has no live terminal here.
pub fn summary_lines(t: &ViewTask, cwd_hint: bool, p: Palette) -> Vec<Line<'static>> {
    let word = live_word(t);
    let mut lines = vec![Line::raw("")];
    let head = match t.state {
        TaskState::Elsewhere => "running in another launcher window · live feed only",
        _ => "no terminal · this agent has finished",
    };
    lines.push(Line::styled(format!(" {head}"), p.secondary()));
    if matches!(t.state, TaskState::Elsewhere) {
        lines.push(Line::styled(
            " terminal is in another launcher window",
            p.muted(),
        ));
    }
    lines.push(Line::raw(""));
    lines.push(kv(
        "Agent",
        vec![Span::styled(
            sanitize(if t.name.is_empty() { "-" } else { &t.name }),
            p.text(),
        )],
        p,
    ));
    lines.push(kv(
        "State",
        vec![
            Span::styled(format!("{} ", glyph_in(t, p)), glyph_style(t, p)),
            Span::styled(word.clone(), state_style(t, &word, p)),
        ],
        p,
    ));
    // What it did first, then when and how it ran, then where the record
    // is: AGENT, STATE, TOOLS, FILES, GOVERNANCE, DURATION, EXIT, MODEL,
    // SPEND, AUDIT.
    lines.push(kv("Tools", tools_row(t, p), p));
    lines.push(kv(
        "Files",
        vec![Span::styled(files_text(t), p.secondary())],
        p,
    ));
    let enforce = enforcement_word(t);
    lines.push(kv(
        "Governance",
        vec![Span::styled(
            governance_text(t),
            enforcement_style(enforce, p),
        )],
        p,
    ));
    if !matches!(t.state, TaskState::Elsewhere) {
        lines.push(kv(
            "Duration",
            vec![Span::styled(elapsed_text(t), p.secondary())],
            p,
        ));
    }
    // The audit's code first, so the tile says what `task_finished` says.
    let exit = match (
        t.recorded_exit,
        t.owned.as_ref().and_then(|o| o.exit_code()),
    ) {
        (Some(c), _) | (None, Some(c)) => format!("exit {c}"),
        _ => "not recorded".to_string(),
    };
    if !matches!(t.state, TaskState::Elsewhere) {
        lines.push(kv("Exit", vec![Span::styled(exit, p.secondary())], p));
    }
    lines.push(kv(
        "Model",
        vec![Span::styled(
            sanitize(if t.model.is_empty() { "-" } else { &t.model }),
            p.text(),
        )],
        p,
    ));
    lines.push(kv(
        "Spend",
        if t.model_calls == 0 && !reports_spend(t) {
            vec![Span::styled("not reported by this engine", p.muted())]
        } else {
            vec![Span::styled(spend_text(t), p.spend())]
        },
        p,
    ));
    lines.push(kv(
        "Audit",
        vec![Span::styled(
            sanitize(&t.audit_path.display().to_string()),
            p.muted(),
        )],
        p,
    ));
    if cwd_hint && matches!(t.state, TaskState::Elsewhere) {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            " keys typed here go nowhere; switch to that window to drive it",
            p.muted(),
        ));
    }
    lines
}

/// The engine as the launcher names it wherever it is shown (tab, rail,
/// column, inspector, form chip): the engine's product name from
/// [`govrun_tui::engine_name`] (`GovRun harness` for the native harness
/// the launcher hosts). The id (`govrun`) stays for config, CLI flags and
/// the session record.
pub fn engine_tab_word(e: govrun_core::EngineId) -> &'static str {
    govrun_tui::engine_name(e)
}

/// The native engine's display word where a tier has no room for
/// `GovRun harness`.
pub use govrun_tui::brand::NATIVE_WORD_SHORT;

/// [`engine_tab_word`] for a fixed-width cell (the Recent table's 12
/// columns): the native harness as [`NATIVE_WORD_SHORT`].
pub fn engine_short_word(e: govrun_core::EngineId) -> &'static str {
    if e == govrun_core::EngineId::Native {
        NATIVE_WORD_SHORT
    } else {
        govrun_tui::engine_name(e)
    }
}

/// The tab at a stage's top-left, over its border: the engine bar, the
/// state glyph, then the agent's name, engine, model and state word,
/// `other window` for an agent another govrun window runs, `scrolled`
/// while the wheel moved it off the live screen, and `zoomed 1/2` while
/// zoomed. Focused: the text in the accent, underlined in the accent;
/// unfocused: muted, except an agent waiting for its user. The model goes
/// first when there is no room, then the zoom badge, then the engine; no
/// word is ever cut in half.
pub fn stage_tab(
    t: Option<&ViewTask>,
    focused: bool,
    zoom: Option<(usize, usize)>,
    width: usize,
    p: Palette,
) -> Line<'static> {
    let text = if focused {
        p.underlined_accent(p.accent())
    } else {
        p.muted()
    };
    let Some(t) = t else {
        // The home screen's pane: no tab of its own.
        return Line::default();
    };
    let word = tile_state_word(t);
    let state = if focused || t.waiting.is_some() {
        state_style(t, &word, p)
    } else {
        p.muted()
    };
    let mut parts = vec![(
        sanitize(if t.name.is_empty() { "-" } else { &t.name }),
        if focused {
            text.add_modifier(Modifier::BOLD)
        } else {
            text
        },
    )];
    let mut drop = Vec::new();
    // Another engine's tile names it (in its colour); the native harness
    // is the default and says nothing. The model is the column's.
    let mut engine_at = None;
    if t.engine != govrun_core::EngineId::Native {
        engine_at = Some(parts.len());
        parts.push((engine_tab_word(t.engine).to_string(), p.engine(t.engine)));
    }
    parts.push((word, state));
    let scrolled = t
        .screen
        .as_ref()
        .map_or(0, |s| lock(s).screen().scrollback());
    if scrolled > 0 && t.is_live() {
        drop.push(parts.len());
        parts.push((format!("scrolled {scrolled}"), p.muted()));
    }
    if let Some((i, n)) = zoom {
        drop.push(parts.len());
        parts.push((format!("zoomed {i}/{n}"), text));
    }
    if t.is_elsewhere() {
        drop.insert(1.min(drop.len()), parts.len());
        parts.push(("other window".to_string(), p.muted()));
    }
    drop.extend(engine_at);
    // The title continues the border's top edge (`╭─ ● name …`), in the
    // border's own colour: the app accent when focused, never the
    // engine's colour.
    let bar = if focused {
        p.border_focus()
    } else {
        p.border()
    };
    let mut spans = vec![
        Span::styled(govrun_tui::glyph("─ ", "- "), bar),
        glyph_span(t, p),
        Span::raw(" "),
    ];
    spans.extend(fit_parts(&parts, &drop, width.saturating_sub(5)));
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// Draws one stage: the rounded border (dropped when `bare`), the tab and
/// foot, and the engine's screen or the agent summary in `inner`. The
/// border is the accent when focused, one step brighter under the pointer.
#[allow(clippy::too_many_arguments)]
fn draw_stage(
    f: &mut Frame,
    app: &App,
    stage: Rect,
    inner: Rect,
    bare: bool,
    id: Option<Uuid>,
    focused: bool,
    hovered: bool,
    zoom: Option<(usize, usize)>,
) -> Option<(Uuid, usize)> {
    let p = app.palette;
    let task = id.and_then(|id| app.tasks.iter().find(|t| t.id == id));
    f.render_widget(Clear, stage);
    let tab_w = if bare {
        stage.width as usize
    } else {
        (stage.width as usize).saturating_sub(4)
    };
    let tab = stage_tab(task, focused, zoom, tab_w, p);
    if bare {
        f.render_widget(
            Paragraph::new(tab),
            Rect::new(stage.x, stage.y, stage.width, 1),
        );
    } else {
        let border = if focused {
            p.border_focus()
        } else if hovered {
            p.border_hover()
        } else {
            p.border()
        };
        let mut block = govrun_tui::rounded(Block::default().borders(Borders::ALL))
            .border_style(border)
            .title(tab);
        if let Some(t) = task {
            let cwd = app.git_dir_of(t);
            block = block.title_bottom(pane_foot_line(
                t,
                &cwd,
                app.git_text_of(t).as_deref(),
                (stage.width as usize).saturating_sub(2),
                p,
            ));
        }
        f.render_widget(block, stage);
    }
    // Bare (no border to carry it): the foot row under the terminal, the
    // same text as a border's bottom edge, muted.
    if bare
        && let Some(t) = task
        && inner.bottom() < stage.bottom()
    {
        let foot = pane_foot_line(
            t,
            &app.git_dir_of(t),
            app.git_text_of(t).as_deref(),
            stage.width as usize,
            p,
        );
        let spans: Vec<Span<'static>> = foot
            .spans
            .into_iter()
            .map(|mut sp| {
                sp.style = p.muted();
                sp
            })
            .collect();
        f.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(stage.x, stage.bottom() - 1, stage.width, 1),
        );
    }
    let Some(t) = task else {
        if app.form.is_some() && focused {
            // The welcome panel and form are drawn after the stages.
            return None;
        }
        let text = vec![
            Line::raw(""),
            Line::styled("No agent in this pane.", p.secondary()),
            Line::styled("n starts a new agent · j/k picks one", p.muted()),
        ];
        f.render_widget(Paragraph::new(text).alignment(Alignment::Center), inner);
        return None;
    };
    if t.shows_screen()
        && let Some(screen) = &t.screen
    {
        let parser = lock(screen);
        let s = parser.screen();
        // The engine's screen is emulated by vt100 and drawn cell by
        // cell: zero-width format characters such as U+202E only affect
        // glyphs inside this pane and never reach the real terminal as
        // control bytes.
        let term = tui_term::widget::PseudoTerminal::new(s)
            .cursor(tui_term::widget::Cursor::default().visibility(false));
        f.render_widget(term, inner);
        // The harness's footer hints (its last row) take no keys while
        // the rail (or another tile) has them: dimmed until typing here.
        if t.engine == govrun_core::EngineId::Native
            && !(focused && app.typing && app.form.is_none())
            && s.scrollback() == 0
        {
            let rows = s.size().0.min(inner.height);
            dim_row(
                f.buffer_mut(),
                Rect {
                    height: rows,
                    ..inner
                },
                p,
            );
        }
        // The engine's cursor shows only while typing into it.
        if focused && app.typing && app.form.is_none() && !s.hide_cursor() && s.scrollback() == 0 {
            let (row, col) = s.cursor_position();
            if row < inner.height && col < inner.width {
                f.set_cursor_position((inner.x + col, inner.y + row));
            }
        }
        return None;
    }
    let lines: Vec<Line> = tile_lines(t, inner.width as usize, p)
        .into_iter()
        .map(|l| clip_words(l.spans, inner.width as usize))
        .collect();
    let (shown, max) = card_window(
        lines,
        app.card_scroll.get(&t.id).copied().unwrap_or(0),
        inner.height as usize,
        inner.width as usize,
        p,
    );
    f.render_widget(Paragraph::new(shown), inner);
    Some((t.id, max))
}

/// Mutes `area`'s last row in place: the muted colour, no bold (a colour,
/// never the dim attribute).
pub fn dim_row(buf: &mut ratatui::buffer::Buffer, area: Rect, p: Palette) {
    if area.height == 0 {
        return;
    }
    let y = area.bottom() - 1;
    let muted = p.muted().fg;
    for x in area.left()..area.right() {
        let cell = &mut buf[(x, y)];
        match muted {
            Some(fg) => {
                cell.set_fg(fg);
                cell.modifier.remove(Modifier::BOLD);
            }
            // Without colour there is no muted shade: the inactive hints
            // go, so they never read as keys that act.
            None => {
                cell.set_symbol(" ");
                cell.modifier = Modifier::empty();
            }
        }
    }
}

/// A finished agent's card in `rows` rows: scrolled down `scroll` rows
/// (clamped), the last row saying how many more there are when it does
/// not fit, rather than clipping. Returns the rows and the largest
/// scroll.
pub fn card_window(
    lines: Vec<Line<'static>>,
    scroll: usize,
    rows: usize,
    width: usize,
    p: Palette,
) -> (Vec<Line<'static>>, usize) {
    if lines.len() <= rows || rows < 2 {
        return (lines, 0);
    }
    // One row keeps the hint while more is below.
    let max = lines.len() - (rows - 1);
    let start = scroll.min(max);
    let below = lines.len().saturating_sub(start + rows - 1);
    if below == 0 {
        let start = lines.len() - rows;
        return (lines[start.min(max)..].to_vec(), max);
    }
    let mut shown: Vec<Line<'static>> = lines[start..start + rows - 1].to_vec();
    shown.push(clip_spans(
        vec![Span::styled(
            format!(" {below} more · wheel or ↑/↓"),
            p.muted(),
        )],
        width,
    ));
    (shown, max)
}

/// The inspector's tab row: `GOVERNANCE` and `EVENTS (n)` (n watch
/// events) in muted text, the active one in primary text underlined in
/// the accent, and the inspected task's engine at the right edge.
#[cfg_attr(not(test), allow(dead_code))]
pub fn inspector_tabs(
    active: InspectorTab,
    engine: Option<&str>,
    watch_count: Option<usize>,
    width: usize,
    p: Palette,
) -> Line<'static> {
    inspector_tabs_with(active, true, engine, watch_count, width, p)
}

/// [`inspector_tabs`]; without `governance` (the column has it) the row
/// is the EVENTS tab alone.
pub fn inspector_tabs_with(
    active: InspectorTab,
    governance: bool,
    engine: Option<&str>,
    watch_count: Option<usize>,
    width: usize,
    p: Palette,
) -> Line<'static> {
    let tab = |name: String, on: bool| {
        if on {
            Span::styled(
                name,
                p.underlined_accent(p.text().add_modifier(Modifier::BOLD)),
            )
        } else {
            Span::styled(name, p.muted())
        }
    };
    let watch = match watch_count {
        Some(n) => format!("Events ({n})"),
        None => "Events".to_string(),
    };
    let mut spans = vec![Span::raw(" ")];
    if governance {
        spans.push(tab(
            "Governance".to_string(),
            active == InspectorTab::Governance,
        ));
        spans.push(Span::raw("   "));
    }
    spans.push(tab(watch, active == InspectorTab::Watch));
    if let Some(e) = engine {
        let used = Line::from(spans.clone()).width();
        let e = format!("{} ", sanitize(e));
        if used + e.width() + 2 <= width {
            spans.push(Span::raw(" ".repeat(width - used - e.width())));
            spans.push(Span::styled(e, p.secondary()));
        }
    }
    clip_spans(spans, width)
}

/// The WATCH row's filter chip: `filter · <agent name>`, the name cut on
/// a word to keep the chip within `width` columns.
pub fn watch_filter_label(name: &str, width: usize) -> String {
    let name = sanitize(if name.is_empty() { "-" } else { name });
    format!("filter · {}", fit(&name, width.saturating_sub(9).max(4)))
}

/// The collapsed inspector's one row: [`one_line_summary`].
/// Formerly `N checked · M blocked · spend n/a
/// · last: tool Bash ls ✓`. The last event goes first when there is no
/// room, then the spend.
pub fn inspector_summary(t: &ViewTask, width: usize, p: Palette) -> Line<'static> {
    one_line_summary(t, width, p)
}

/// The fact that ends the one-line summary: the egress when it was
/// recorded, else the spend when the engine reported one, else that
/// egress is not tracked.
fn summary_fact(t: &ViewTask) -> String {
    let egress = t
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::NetworkDestination { .. }))
        .count();
    if egress > 0 {
        format!("egress {egress}")
    } else if t.model_calls > 0 && t.spend_usd.is_finite() {
        format!("spend {}", govrun_core::money::usd_text_f64(t.spend_usd))
    } else {
        "egress not tracked".to_string()
    }
}

/// The one summary line of the narrow terminals, in one format
/// everywhere: `<state> · N checked · M blocked · <egress or spend fact>`
/// (`N recorded` on an observed agent). The fact goes first when there
/// is no room, then the blocked count.
pub fn one_line_summary(t: &ViewTask, width: usize, p: Palette) -> Line<'static> {
    let word = tile_state_word(t);
    let mut parts = vec![
        (word.clone(), state_style(t, &word, p)),
        (
            format!("{} {}", t.checked(), counter_word(t)),
            p.secondary(),
        ),
    ];
    let blocked = blocked_part(t, p);
    let has_blocked = blocked.is_some();
    parts.extend(blocked);
    parts.push((summary_fact(t), p.muted()));
    let drop: &[usize] = if has_blocked { &[3, 2] } else { &[2] };
    let mut spans = vec![Span::raw(" ")];
    spans.extend(fit_parts(&parts, drop, width.saturating_sub(1)));
    clip_spans(spans, width)
}

/// Draws the inspector card: the tab row and the active tab's body, or
/// the one summary row when collapsed. Returns how far the watch feed can
/// scroll up.
#[allow(clippy::too_many_arguments)]
fn draw_inspector(
    f: &mut Frame,
    app: &App,
    task: Option<&ViewTask>,
    area: Rect,
    collapsed: bool,
    narrow: bool,
    p: Palette,
) -> usize {
    let width = area.width as usize;
    let mut scroll_max = 0;
    if collapsed {
        let line = match task {
            Some(t) => inspector_summary(t, width, p),
            None => Line::styled(" nothing inspected · pick an agent", p.muted()),
        };
        f.render_widget(Paragraph::new(line), area);
        return scroll_max;
    }
    let tab = app.inspector_tab(app.cols);
    // The watch feed is the focused agent's: a labelled chip says so, in
    // place of a bare engine name.
    let filter = task
        .filter(|_| tab == InspectorTab::Watch)
        .map(|t| watch_filter_label(&t.name, width / 2));
    let mut lines = vec![inspector_tabs_with(
        tab,
        !app.column_shown(app.cols),
        filter.as_deref(),
        task.map(|t| watch_rows(t).len()),
        width,
        p,
    )];
    let body = (area.height as usize).saturating_sub(1);
    match (tab, task) {
        (_, None) => {
            // Cut on a word with `…` in a narrow inspector.
            let mut spans = vec![Span::raw(" ")];
            spans.extend(fit_parts(
                &[
                    ("nothing to inspect yet".to_string(), p.muted()),
                    ("an agent shows here once it starts".to_string(), p.muted()),
                ],
                &[],
                width.saturating_sub(1),
            ));
            for s in &mut spans {
                s.style = p.muted().patch(s.style);
            }
            lines.push(Line::from(spans));
        }
        (InspectorTab::Governance, Some(t)) => {
            lines.extend(governance_lines(t, app.connected, width, narrow, p));
        }
        (InspectorTab::Watch, Some(t)) => {
            lines.push(watch_header(width, p));
            let rows = body.saturating_sub(1);
            let all = watch_rows(t);
            // The wheel scrolls up from the newest rows.
            scroll_max = all.len().saturating_sub(rows);
            let up = app.watch_scroll.min(scroll_max);
            let skip = scroll_max - up;
            if all.is_empty() {
                lines.push(Line::styled(" no events yet", p.muted()));
            }
            lines.extend(
                all[skip..]
                    .iter()
                    .take(rows)
                    .map(|r| watch_line(r, width, p)),
            );
        }
    }
    f.render_widget(Paragraph::new(lines), area);
    scroll_max
}

/// The first-run line under the welcome hints, shown while no agent was
/// ever recorded.
pub use govrun_tui::brand::FIRST_RUN;

/// [`FIRST_RUN`] for `width` columns: one line when it fits, else its two
/// halves on two lines, each cut on a word if it must be.
pub fn first_run_lines(width: usize) -> Vec<String> {
    if FIRST_RUN.width() <= width {
        return vec![FIRST_RUN.to_string()];
    }
    FIRST_RUN
        .split(" · ")
        .map(|half| fit(half, width))
        .collect()
}

/// Rows the form body takes: the engine row, the model box and its note,
/// the prompt and name boxes, and the hint row.
const FORM_BODY_ROWS: usize = 12;
/// Rows of the boxed form, border included: the body, a top gap and an
/// error row.
const BOX_ROWS: u16 = FORM_BODY_ROWS as u16 + 4;

/// What the welcome panel shows in the rows it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WelcomePlan {
    /// The wordmark block.
    pub banner: bool,
    /// Blank rows between the parts, and a row kept for a form error.
    pub gaps: bool,
}

impl WelcomePlan {
    /// The rows this plan takes.
    pub fn rows(self, banner_rows: usize, first_run: usize) -> usize {
        let g = usize::from(self.gaps);
        let block = if self.banner { banner_rows + g } else { 0 };
        g + block + 1 + first_run + g + FORM_BODY_ROWS + g
    }
}

/// The fullest welcome panel that fits `height` rows: the form and its
/// hints always; then the gaps and wordmark when they fit.
pub fn welcome_plan(height: usize, banner_rows: usize, first_run: usize) -> WelcomePlan {
    let plans = [(true, true), (true, false), (false, true), (false, false)];
    for (banner, gaps) in plans {
        let plan = WelcomePlan { banner, gaps };
        if plan.rows(banner_rows, first_run) <= height {
            return plan;
        }
    }
    WelcomePlan {
        banner: false,
        gaps: false,
    }
}

const LAUNCHER_FACE: [&str; 4] = [
    "  •╲     ╱•  ",
    "   ▄█████▄   ",
    "  █       █  ",
    "   ▀█████▀   ",
];
const LAUNCHER_FACE_ASCII: [&str; 4] = [
    "  o\\     /o  ",
    "   .-----.   ",
    "  | o _ o |  ",
    "   '-----'   ",
];
const LAUNCHER_FACE_GAP: usize = 2;

fn launcher_face_ascii(p: Palette) -> bool {
    !p.color() || govrun_tui::ascii_terminal()
}

fn launcher_title(version: &str, p: Palette) -> String {
    if launcher_face_ascii(p) {
        format!("{}  {}", govrun_tui::PRODUCT, sanitize(version))
    } else {
        format!("{} · {}", govrun_tui::PRODUCT, sanitize(version))
    }
}

/// The launcher head's frame at `tick`: 1 on the idle blink (one tick in
/// [`govrun_mascot::BLINK_EVERY`]), else 0; still when not `animate`.
pub(crate) fn launcher_face_frame(tick: u32, animate: bool) -> u8 {
    let every = govrun_mascot::BLINK_EVERY;
    u8::from(animate && tick % every == every - 1)
}

fn launcher_face_fits(width: usize, title: &str, mascot_mode: govrun_tui::MascotMode) -> bool {
    mascot_mode != govrun_tui::MascotMode::Off
        && width
            >= 1 + LAUNCHER_FACE[0].width()
                + LAUNCHER_FACE_GAP
                + title.width().max(govrun_tui::HARNESS_BY.width())
}

fn launcher_color(p: Palette, rgb: (u8, u8, u8)) -> Option<Color> {
    p.raw(rgb)
}

fn launcher_face_style(p: Palette) -> Style {
    let rgb = govrun_tui::theme::guardian_shell_rgb(p.light);
    launcher_color(p, rgb).map_or(Style::default(), |fg| Style::default().fg(fg))
}

/// Row `i` of the launcher's head: the idle Guardian (blinking on frame
/// 1), a grey shell and the grey visor, the same grammar as the harness.
fn launcher_face_row(i: usize, frame: u8, p: Palette) -> Vec<Span<'static>> {
    use govrun_mascot::WardenState as W;
    let tick = if frame == 1 {
        govrun_mascot::BLINK_EVERY - 1
    } else {
        0
    };
    let ascii = launcher_face_ascii(p);
    let [l, m, r] = govrun_mascot::face(W::Idle, tick, ascii);
    if ascii {
        if i == 2 {
            return vec![Span::raw(format!("  | {l} {m} {r} |  "))];
        }
        return vec![Span::raw(LAUNCHER_FACE_ASCII[i])];
    }
    let body = launcher_face_style(p);
    if i != 2 {
        return vec![Span::styled(LAUNCHER_FACE[i], body)];
    }
    let visor = launcher_color(p, govrun_tui::theme::guardian_visor_rgb(W::Idle, p.light))
        .unwrap_or(govrun_tui::theme::DEFAULT);
    let eyes = launcher_color(
        p,
        govrun_tui::theme::guardian_eyes_rgb(W::Idle, tick, p.light),
    )
    .unwrap_or(govrun_tui::theme::DEFAULT);
    vec![
        Span::raw("  "),
        Span::styled("█", body),
        Span::styled(
            format!(" {l} {m} {r} "),
            Style::default().fg(eyes).bg(visor),
        ),
        Span::styled("█", body),
        Span::raw("  "),
    ]
}

fn launcher_brand_layout(version: &str, width: usize, p: Palette) -> (bool, Vec<String>) {
    let title = launcher_title(version, p);
    let mascot_mode =
        govrun_tui::MascotMode::from_env(std::env::var("GOVRUN_MASCOT").ok().as_deref());
    let face = launcher_face_fits(width, &title, mascot_mode);
    let face_w = if face {
        LAUNCHER_FACE[0].width() + LAUNCHER_FACE_GAP
    } else {
        0
    };
    let text_w = width.saturating_sub(1 + face_w);
    // The same top as the harness: the block wordmark
    // and `0.1.0 · harness by SecureVector`, nothing else; the one-row
    // title where the block does not fit or glyphs are off.
    let block = text_w >= govrun_tui::BLOCK_COLS && govrun_tui::wordmark_is_block(p.mascot_mode());
    let mut byline = format!("{} · {}", sanitize(version), govrun_tui::BYLINE);
    if byline.width() > text_w {
        byline = format!("{} · {}", sanitize(version), govrun_tui::BY_SECUREVECTOR);
    }
    let text = if block {
        let [top, bottom] = govrun_tui::BLOCK_ROWS;
        vec![top.to_string(), bottom.to_string(), byline]
    } else {
        vec![title, byline]
    };
    let mut rows = Vec::new();
    if face {
        // A short text block is centred on the face; the draw centres the
        // face on a taller one.
        rows.resize(
            LAUNCHER_FACE.len().saturating_sub(text.len()) / 2,
            String::new(),
        );
    }
    rows.extend(text);
    if face {
        rows.resize(rows.len().max(LAUNCHER_FACE.len()), String::new());
    }
    (face, rows)
}

/// The new-agent form in the focused stage's terminal area `area`.
/// `welcome` (the stage has no live terminal) fills it with the welcome
/// panel, anchored to its top: the GovRun wordmark (on the home screen
/// with its SecureVector line), the key hints, the first-run line, then
/// the form. Otherwise the form is a box across the top of the stage, over
/// the engine's screen. Records each field and engine chip in `hits`.
/// Returns the row under the form's last drawn row.
fn draw_form(
    f: &mut Frame,
    app: &App,
    area: Rect,
    welcome: bool,
    room: Rect,
    hits: &mut HitMap,
) -> Option<u16> {
    let Some(form) = &app.form else {
        return None;
    };
    let p = app.palette;
    let width = area.width as usize;
    let (mut face, mut rows) = launcher_brand_layout(&app.version, width, p);
    let first_run = if app.tasks.is_empty() {
        first_run_lines(width.saturating_sub(1))
    } else {
        Vec::new()
    };
    // The welcome panel needs its own stage; in a pane too short for the
    // form (a stacked split at 80x24) the form is boxed instead, so it
    // keeps its border and hint row.
    let mut plan = welcome_plan(area.height as usize, rows.len(), first_run.len());
    if face && !plan.banner {
        let text_w = width.saturating_sub(1);
        let _ = text_w;
        let compact_rows = vec![
            launcher_title(&app.version, p),
            format!("{} · {}", sanitize(&app.version), govrun_tui::BYLINE),
        ];
        let compact_plan = welcome_plan(area.height as usize, compact_rows.len(), first_run.len());
        if compact_plan.banner {
            face = false;
            rows = compact_rows;
            plan = compact_plan;
        }
    }
    let tight = WelcomePlan {
        banner: false,
        gaps: false,
    };
    let welcome = welcome && tight.rows(0, first_run.len()) <= area.height as usize;
    let rect = if welcome {
        area
    } else {
        // The form covers the agent's screen: the whole pane is cleared
        // first, so nothing of the tile shows through around the box.
        f.render_widget(Clear, area);
        // A pane shorter than the box lends it the panes' whole area.
        let area = if area.height < BOX_ROWS && room.height > area.height {
            Rect::new(room.x, room.y, room.width, room.height)
        } else {
            area
        };
        // No engine row: one row shorter.
        let h = (BOX_ROWS - u16::from(!form.engine_row())).min(area.height);
        let rect = Rect::new(area.x, area.y, area.width, h);
        let block = govrun_tui::rounded(Block::default().borders(Borders::ALL))
            .border_style(p.border_focus())
            .style(p.card())
            .title(Span::styled(
                " new agent ",
                p.accent().add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(rect);
        f.render_widget(Clear, rect);
        f.render_widget(block, rect);
        hits.push(rect, Target::Form);
        inner
    };
    if welcome {
        hits.push(rect, Target::Form);
    }
    let width = rect.width as usize;
    let gaps = !welcome || plan.gaps;
    let mut y = rect.y;
    if welcome {
        y += u16::from(plan.gaps);
        if plan.banner {
            let face_frame =
                launcher_face_frame(app.wait_tick, app.mascot_animate && !app.reduced_motion);
            let face_off = rows.len().saturating_sub(LAUNCHER_FACE.len()) / 2;
            for (i, row) in rows.iter().enumerate() {
                if y >= rect.bottom() {
                    break;
                }
                let mut spans = vec![Span::raw(" ")];
                if face {
                    if (face_off..face_off + LAUNCHER_FACE.len()).contains(&i) {
                        spans.extend(launcher_face_row(i - face_off, face_frame, p));
                    } else {
                        spans.push(Span::raw(" ".repeat(LAUNCHER_FACE[0].width())));
                    }
                    spans.push(Span::raw(" ".repeat(LAUNCHER_FACE_GAP)));
                }
                // The byline is the last row with text.
                let byline_row = rows.iter().rposition(|r| !r.is_empty()).unwrap_or(0);
                let style = if i == byline_row {
                    p.secondary()
                } else if i < byline_row && !row.is_empty() {
                    p.accent().add_modifier(Modifier::BOLD)
                } else {
                    p.muted()
                };
                spans.push(Span::styled(row.to_string(), style));
                f.render_widget(
                    Paragraph::new(clip_words(spans, width)),
                    Rect::new(rect.x, y, rect.width, 1),
                );
                y += 1;
            }
            y += u16::from(plan.gaps);
        }
        if y < rect.bottom() {
            f.render_widget(
                Paragraph::new(Line::from(welcome_hints(width, p))),
                Rect::new(rect.x, y, rect.width, 1),
            );
            y += 1;
        }
        for line in &first_run {
            if y >= rect.bottom() {
                break;
            }
            f.render_widget(
                Paragraph::new(Line::styled(format!(" {line}"), p.muted())),
                Rect::new(rect.x, y, rect.width, 1),
            );
            y += 1;
        }
        y += u16::from(plan.gaps);
    } else {
        y += 1;
    }
    let label_w = 8;
    let focus = |i: usize| {
        if form.field == i {
            p.accent().add_modifier(Modifier::BOLD)
        } else {
            p.muted()
        }
    };
    // Engine chips: the native harness, each detected engine, then auto;
    // the chosen one filled. No row at all with the other engines off:
    // there is nothing to choose.
    if form.engine_row() {
        let mut chips = vec![
            Span::styled(format!(" {:<label_w$}", "engine"), focus(0)),
            Span::raw(" "),
        ];
        let mut x = (label_w + 2) as u16;
        let mut chip_hits = Vec::new();
        for (i, c) in form.choices.iter().enumerate() {
            // The chosen engine: the selection band, bold; the others
            // muted. A filled pill is only for `waiting for you`.
            let style = if i == form.engine_idx {
                p.selected_card()
                    .patch(p.text())
                    .add_modifier(Modifier::BOLD)
            } else {
                p.muted()
            };
            let text = p.chip(c.display());
            let w = text.width() as u16;
            chip_hits.push((x, w, i));
            chips.push(Span::styled(text, style));
            chips.push(Span::raw(" "));
            x += w + 1;
            // What the repository already uses, as a hint beside its
            // engine (the selection stays on the harness).
            if let crate::app::Choice::Engine(d) = c
                && let Some((id, marker)) = form.repo_marker
                && id == d.id
            {
                let hint = format!("found {marker}");
                x += hint.width() as u16 + 1;
                chips.push(Span::styled(hint, p.muted()));
                chips.push(Span::raw(" "));
            }
        }
        if y < rect.bottom() {
            f.render_widget(
                Paragraph::new(clip_spans(chips, width)),
                Rect::new(rect.x, y, rect.width, 1),
            );
            for (cx, w, i) in chip_hits {
                if cx + w <= rect.width {
                    hits.push(Rect::new(rect.x + cx, y, w, 1), Target::EngineChip(i));
                }
            }
            y += 1;
        }
    }
    // Boxed text fields with placeholders and a visible cursor.
    let field_w = width.saturating_sub(label_w + 2);
    let tail = |s: &str| {
        let s = sanitize(s);
        let mut w = s.width();
        let mut chars = s.chars();
        while w > field_w.saturating_sub(3) {
            match chars.next() {
                Some(c) => w -= c.width().unwrap_or(0),
                None => break,
            }
        }
        chars.as_str().to_string()
    };
    let default_name = form.default_name(&app.ctx.cwd, app.names_here());
    let name_hint = format!("default: {default_name}");
    let model_hint = model_placeholder(form.engine_row());
    let fields: [(&str, usize, String, &str); 3] = [
        ("model", 1, tail(&form.model), &model_hint),
        (
            "prompt",
            2,
            tail(&form.prompt),
            "what the agent should do (optional)",
        ),
        ("name", 3, tail(&form.name), &name_hint),
    ];
    let mut cursor: Option<(u16, u16)> = None;
    for (label, idx, text, placeholder) in fields {
        if y + 3 > rect.bottom() {
            break;
        }
        let label_rect = Rect::new(rect.x, y + 1, label_w as u16 + 1, 1);
        f.render_widget(
            Paragraph::new(Span::styled(format!(" {label:<label_w$}"), focus(idx))),
            label_rect,
        );
        let box_rect = Rect::new(rect.x + label_w as u16 + 1, y, field_w as u16, 3);
        hits.push(
            Rect::new(rect.x, y, label_w as u16 + 1 + field_w as u16, 3),
            Target::FormField(idx),
        );
        let block = govrun_tui::square(Block::default().borders(Borders::ALL)).border_style(
            if form.field == idx {
                p.border_focus()
            } else {
                p.border()
            },
        );
        let inner = block.inner(box_rect);
        f.render_widget(block, box_rect);
        let (shown, style) = if text.is_empty() {
            (placeholder.to_string(), p.muted())
        } else {
            (text.clone(), p.text())
        };
        f.render_widget(
            Paragraph::new(Span::styled(fit(&shown, inner.width as usize), style)),
            inner,
        );
        if form.field == idx {
            let x = inner.x + text.width() as u16;
            if x < inner.right() {
                cursor = Some((x, inner.y));
            }
        }
        y += 3;
        // Under the model: which engine auto picks, or a mismatch warning.
        // On auto the row is kept even when empty, so the prompt does not
        // jump while the model is typed; another engine has no blank row.
        let note = form.engine_note();
        let note_row = note.is_some() || matches!(form.choice(), crate::app::Choice::Auto);
        if idx == 1 && note_row && y < rect.bottom() {
            if let Some((note, warn)) = note {
                let style = if warn { p.ask() } else { p.muted() };
                f.render_widget(
                    Paragraph::new(clip_words(
                        vec![
                            Span::raw(" ".repeat(label_w + 2)),
                            Span::styled(note, style),
                        ],
                        width,
                    )),
                    Rect::new(rect.x, y, rect.width, 1),
                );
            }
            y += 1;
        }
    }
    // Where the agent starts: here in a tile, or (Ctrl-T) in a new
    // terminal window.
    if y < rect.bottom() {
        let (now, other, style) = if form.window {
            (FORM_WINDOW, FORM_HERE, p.accent())
        } else {
            (FORM_HERE, FORM_WINDOW, p.text())
        };
        f.render_widget(
            Paragraph::new(clip_spans(
                vec![
                    Span::styled(format!(" {:<label_w$}", "where"), p.muted()),
                    Span::raw(" "),
                    Span::styled(now, style),
                    Span::styled(format!(" · Ctrl-T: {other}"), p.muted()),
                ],
                width,
            )),
            Rect::new(rect.x, y, rect.width, 1),
        );
        y += 1;
    }
    // The error takes its own row when there is room for gaps, else the
    // hint row's place.
    let error_row = form.error.as_ref().filter(|_| y < rect.bottom());
    if let Some(e) = error_row {
        f.render_widget(
            Paragraph::new(Line::styled(format!(" {}", fit(e, width)), p.deny())),
            Rect::new(rect.x, y, rect.width, 1),
        );
        y += 1;
    } else if gaps {
        y += 1;
    }
    if y < rect.bottom() && (gaps || error_row.is_none()) {
        f.render_widget(
            Paragraph::new(form_hints(form.field == 0 && form.engine_row(), width, p)),
            Rect::new(rect.x, y, rect.width, 1),
        );
        y += 1;
    }
    if let Some(c) = cursor {
        f.set_cursor_position(c);
    }
    Some(y.min(rect.bottom()))
}

/// The model field's placeholder: with an engine row, a model for each
/// kind of engine; without one (the native harness alone), two models
/// from the native catalog: the default, and the first of another
/// provider (`e.g. claude-sonnet-5, gpt-5.5`), never another product's
/// model reference.
pub fn model_placeholder(engine_row: bool) -> String {
    if engine_row {
        return "e.g. claude, gpt-5.5, opencode/big-pickle".to_string();
    }
    let default = govrun_core::NATIVE_DEFAULT_MODEL;
    let catalog = govrun_provider::Catalog::bundled();
    let other = catalog
        .iter()
        .find(|m| m.id.starts_with("gpt-"))
        .or_else(|| catalog.iter().find(|m| !m.id.starts_with("claude")))
        .map(|m| m.id.clone());
    match other {
        Some(o) => format!("e.g. {default}, {o}"),
        None => format!("e.g. {default}"),
    }
}

/// The form's key hints, fitted to `width` by dropping whole hints
/// (`Shift-Tab back` first, then `←/→ engine`, then `Tab next field`), so
/// no hint is cut mid-word. `engine_row` adds the arrows hint.
pub fn form_hints(engine_row: bool, width: usize, p: Palette) -> Line<'static> {
    let mut hints: Vec<(&str, &str)> = vec![("Enter", " launch"), ("Tab", " next field")];
    let back = ("Shift-Tab", " back");
    let arrows = ("←/→", " engine");
    hints.push(back);
    if engine_row {
        hints.push(arrows);
    }
    hints.push(("Esc", " close"));
    let line = |hints: &[(&str, &str)]| {
        let mut spans = vec![Span::raw(" ")];
        for (i, (key, what)) in hints.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(key.to_string(), p.key()));
            spans.push(Span::styled(what.to_string(), p.muted()));
        }
        Line::from(spans)
    };
    for drop in [
        &[][..],
        &["Shift-Tab"],
        &["Shift-Tab", "←/→"],
        &["Shift-Tab", "←/→", "Tab"],
    ] {
        let kept: Vec<(&str, &str)> = hints
            .iter()
            .filter(|(k, _)| !drop.contains(k))
            .copied()
            .collect();
        let l = line(&kept);
        if l.width() <= width {
            return l;
        }
    }
    clip_words(line(&hints[..1]).spans, width)
}

/// The key hints in the welcome panel, the longest form that fits
/// `width` columns; never cut. The form has the keys while it is open, so
/// the hints say how to reach GovRun mode's.
pub fn welcome_hints(width: usize, p: Palette) -> Vec<Span<'static>> {
    let forms: [&[(&str, &str)]; 3] = [
        &[
            ("Enter", " launches · "),
            ("Esc", " closes the form · "),
            ("?", " shows every key"),
        ],
        &[
            ("Enter", " launches · "),
            ("Esc", " closes · "),
            ("?", " keys"),
        ],
        &[("?", " keys")],
    ];
    for form in forms {
        let mut spans = vec![Span::raw(" ")];
        for (key, what) in form {
            spans.push(Span::styled(key.to_string(), p.key()));
            spans.push(Span::styled(what.to_string(), p.muted()));
        }
        if Line::from(spans.clone()).width() <= width {
            return spans;
        }
    }
    Vec::new()
}

/// Removes SGR escapes from a banner row.
fn strip_ansi(row: &str) -> String {
    let mut out = String::new();
    let mut chars = row.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Turns a banner row with SGR escapes into spans: each escape's colour
/// (24-bit or indexed) becomes a span foreground; the mascot's own
/// palette is kept as is.
fn ansi_spans(row: &str, plain: &str, p: Palette) -> Vec<Span<'static>> {
    if !p.color() {
        return vec![Span::raw(plain.to_string())];
    }
    let mut spans = Vec::new();
    let mut style = Style::default();
    let mut text = String::new();
    let mut chars = row.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            text.push(c);
            continue;
        }
        if !text.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut text), style));
        }
        let mut seq = String::new();
        for n in chars.by_ref() {
            if n.is_ascii_alphabetic() {
                seq.push(n);
                break;
            }
            seq.push(n);
        }
        let body = seq.trim_start_matches('[').trim_end_matches('m');
        let nums: Vec<u8> = body.split(';').filter_map(|s| s.parse().ok()).collect();
        let mut i = 0;
        while i < nums.len() {
            match nums[i] {
                0 => style = Style::default(),
                // Bold as bold (the wordmark); faint as the muted colour,
                // never the dim attribute.
                1 => style = style.add_modifier(Modifier::BOLD),
                2 => {
                    if let Some(c) = p.muted().fg {
                        style = style.fg(c);
                    }
                }
                22 => style = style.remove_modifier(Modifier::BOLD),
                38 | 48 => {
                    let (c, used) = match govrun_tui::sgr_color(&nums[i + 1..]) {
                        Some(found) => found,
                        None => {
                            i += 1;
                            continue;
                        }
                    };
                    // On the light theme the mascot's greys would vanish:
                    // the text tone, no background.
                    // (The text tone at this palette's depth.)
                    match govrun_tui::theme::mascot_colour(c, nums[i] == 38, p.light) {
                        Some(_) if p.light => style.fg = p.text().fg,
                        Some(c) if nums[i] == 38 => style = style.fg(c),
                        Some(c) => style = style.bg(c),
                        None => style.bg = None,
                    }
                    i += used;
                }
                39 => style.fg = None,
                49 => style.bg = None,
                _ => {}
            }
            i += 1;
        }
    }
    if !text.is_empty() {
        spans.push(Span::styled(text, style));
    }
    spans
}

/// The key reference `?` shows: the two modes and nothing else.
/// The keys the `?` overlay lists: the footer's own (`n s x g ? q`) and
/// the two the footer has no room for (`↑/↓`, Ctrl-G), one vocabulary
/// with the footer and the header.
pub const HELP_KEYS: &[(&str, &str)] = &[
    ("n", "new agent"),
    ("s", "split: the next running agent in its own tile"),
    ("x", "stop the focused agent, or close an empty tile"),
    ("r", "restart: resume a finished session here"),
    ("t / a", "new terminal window / pull one into a tile"),
    ("g  [ ]", "governance column: open or collapse · [ ] resize"),
    ("↑/↓ Tab", "pick an agent · Tab: next tile, then the column"),
    (
        "Ctrl-G",
        "type into the focused agent (Enter too); Ctrl-G again comes back here",
    ),
    ("?", "this list (Esc); /mouse off frees the mouse"),
    (
        "q",
        "quit (asks once while agents run); Ctrl-C twice exits at once",
    ),
];

/// Columns before a help row's text: four of margin and twelve for the
/// key.
const HELP_KEY_COLS: usize = 16;

/// The `?` overlay's rows for `width` columns: [`HELP_KEYS`], each
/// wrapped on words into `width` (the continuation rows under the text),
/// so no row is ever cut mid-sentence.
pub fn help_lines(width: usize, connected: bool, p: Palette) -> Vec<Line<'static>> {
    let what_w = width.saturating_sub(HELP_KEY_COLS).max(12);
    let mut lines = vec![Line::styled(
        "  keys on the rail · none of them reaches the agent",
        p.accent().add_modifier(Modifier::BOLD),
    )];
    for (key, what) in HELP_KEYS {
        for (i, row) in wrap_words(what, what_w).into_iter().enumerate() {
            let lead = if i == 0 {
                Span::styled(
                    format!("    {key:<12}"),
                    p.key().add_modifier(Modifier::BOLD),
                )
            } else {
                Span::raw(" ".repeat(HELP_KEY_COLS))
            };
            lines.push(Line::from(vec![lead, Span::styled(row, p.text())]));
        }
    }
    // The app's state, which the header no longer shows (no blank row
    // above it: the 24-row box keeps the glyph legend whole).
    let (app_text, app_style) = if connected {
        ("app connected", p.success())
    } else {
        (govrun_tui::brand::STANDALONE_DETECTION_OFF, p.muted())
    };
    for (i, row) in wrap_words(app_text, what_w).into_iter().enumerate() {
        let lead = if i == 0 {
            Span::styled(format!("    {:<12}", "app"), p.key())
        } else {
            Span::raw(" ".repeat(HELP_KEY_COLS))
        };
        lines.push(Line::from(vec![lead, Span::styled(row, app_style)]));
    }
    // The glyphs the rail and the column use, here rather than on the
    // rail.
    lines.push(Line::raw(""));
    lines.push(Line::styled("  what the glyphs mean", p.heading()));
    for l in legend_lines(width.saturating_sub(2), false, p) {
        let mut spans = vec![Span::raw("  ")];
        spans.extend(l.spans);
        lines.push(Line::from(spans));
    }
    lines
}

/// The help overlay's box width on a terminal `cols` wide: 66 columns,
/// or the width less a margin on a narrower terminal.
pub fn help_box_width(cols: u16) -> u16 {
    66.min(cols.saturating_sub(4))
}

/// The help overlay: the GovRun wordmark as its title, then the keys.
/// The wordmark is left out when the terminal is too short for both.
fn draw_help(f: &mut Frame, app: &App, area: Rect) -> usize {
    let p = app.palette;
    let w = help_box_width(area.width);
    let keys = help_lines(usize::from(w.saturating_sub(2)), app.connected, p);
    let mark = govrun_tui::wordmark(p.mascot_mode());
    let max_h = area.height.saturating_sub(2);
    let with_mark = keys.len() + mark.len() + 3 <= max_h as usize;
    let mut lines: Vec<Line> = Vec::new();
    if with_mark {
        for row in &mark {
            let plain = strip_ansi(row);
            let mut spans = vec![Span::raw("  ")];
            spans.extend(ansi_spans(row, &plain, p));
            lines.push(Line::from(spans));
        }
        lines.push(Line::raw(""));
    }
    lines.extend(keys);
    let h = (lines.len() as u16 + 2).min(max_h);
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    );
    let mut block = govrun_tui::rounded(Block::default().borders(Borders::ALL))
        .border_style(p.border_focus())
        .style(p.card());
    if !with_mark {
        block = block.title(Span::styled(
            format!(" {} keys ", govrun_tui::PRODUCT),
            p.accent().add_modifier(Modifier::BOLD),
        ));
    }
    let inner = block.inner(rect);
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    // Taller than the terminal: it scrolls (`↑`/`↓` or `j`/`k`), the last
    // row saying how much more there is.
    let rows = inner.height as usize;
    let max = lines.len().saturating_sub(rows.saturating_sub(1));
    if lines.len() > rows && rows > 1 {
        let start = app.help_scroll.min(max);
        let below = lines.len().saturating_sub(start + rows - 1);
        let mut shown: Vec<Line> = lines.into_iter().skip(start).take(rows - 1).collect();
        if below > 0 {
            shown.push(Line::styled(
                format!("  {below} more · ↑/↓ scroll"),
                p.muted(),
            ));
        }
        f.render_widget(Paragraph::new(shown), inner);
        return max;
    }
    f.render_widget(Paragraph::new(lines), inner);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Depth;
    use chrono::Utc;
    use govrun_core::EngineId;
    use ratatui::style::Color;
    use std::path::PathBuf;

    const ON: Palette = Palette {
        depth: Depth::True,
        light: false,
    };
    const OFF: Palette = Palette {
        depth: Depth::None,
        light: false,
    };

    fn ev(kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            at: Utc::now(),
            kind,
        }
    }

    fn task(state: TaskState) -> ViewTask {
        let mut t = ViewTask::from_audit(Uuid::new_v4(), PathBuf::from("/tmp/x.jsonl"));
        t.state = state;
        t.model = "claude".to_string();
        t
    }

    /// `row` without a trailing `  HH:MM` stamp and the spaces
    /// before it.
    fn strip_stamp(row: &str) -> String {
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

    /// `r` without its `HH:MM`, for the tests of the words.
    fn no_stamp(mut r: CallRow) -> CallRow {
        r.at.clear();
        r
    }

    fn text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn a_finished_harness_tile_shows_its_conversation_or_falls_back() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let dir = tempfile::tempdir().unwrap();
        let mut t = task(fin(Some(0)));
        t.engine = govrun_core::EngineId::Native;
        t.cwd = dir.path().to_path_buf();
        // No log: the summary, and the dim line.
        let texts: Vec<String> = tile_lines(&t, 200, ON).iter().map(text).collect();
        assert!(
            texts.iter().any(|l| l.trim() == crate::history::NO_HISTORY),
            "{texts:#?}"
        );
        assert!(texts.iter().any(|l| l.contains("no terminal")));
        // With a log: the user and assistant lines, redacted, and the keys.
        let p = crate::history::log_path(dir.path(), t.id);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            "{\"t\":\"user\",\"turn\":1,\"text\":\"add tests\"}\n{\"t\":\"assistant\",\"turn\":1,\"blocks\":[{\"Text\":\"added, token sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"}]}\n",
        )
        .unwrap();
        let texts: Vec<String> = tile_lines(&t, 200, ON).iter().map(text).collect();
        assert!(
            texts.iter().any(|l| l.trim() == "› add tests"),
            "{texts:#?}"
        );
        assert!(texts.iter().any(|l| l.contains("added, token")));
        assert!(!texts.iter().any(|l| l.contains("AAAAAAAAAAAAAAAAAAAA")));
        assert_eq!(texts.last().unwrap().trim(), crate::history::FINISHED_ROW);
        // `r` resumes it with its short id.
        let spec = crate::app::resume_spec(&t).unwrap();
        assert_eq!(
            spec.args,
            vec!["--resume".to_string(), crate::app::short_id(t.id)]
        );
        assert_eq!(spec.model, "claude");
        // Another engine keeps the summary.
        t.engine = govrun_core::EngineId::ClaudeCode;
        assert!(crate::app::resume_spec(&t).is_none());
        let texts: Vec<String> = tile_lines(&t, 200, ON).iter().map(text).collect();
        assert!(texts.iter().any(|l| l.trim() == crate::history::NO_HISTORY));
    }

    #[test]
    fn a_finished_tile_draws_the_answers_markdown_not_its_marks() {
        govrun_tui::glyphs::force(Some(false));
        let dir = tempfile::tempdir().unwrap();
        let mut t = task(fin(Some(0)));
        t.engine = govrun_core::EngineId::Native;
        t.cwd = dir.path().to_path_buf();
        let p = crate::history::log_path(dir.path(), t.id);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            "{\"t\":\"assistant\",\"turn\":1,\"blocks\":[{\"Text\":\"## Done\\n- **ok** now\"}]}\n",
        )
        .unwrap();
        let texts: Vec<String> = tile_lines(&t, 200, ON).iter().map(text).collect();
        assert!(texts.iter().any(|l| l.trim() == "Done"), "{texts:#?}");
        assert!(
            texts.iter().any(|l| l.trim() == "\u{2022} ok now"),
            "{texts:#?}"
        );
        assert!(!texts.iter().any(|l| l.contains("##") || l.contains("**")));
    }

    fn fin(code: Option<i32>) -> TaskState {
        TaskState::Finished {
            exit_code: code,
            at: Utc::now(),
        }
    }

    #[test]
    fn glyphs_follow_state() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let now = std::time::Instant::now();
        assert_eq!(glyph(&task(TaskState::Running { since: now })), "●");
        let idle = task(TaskState::Idle { since: now });
        assert_eq!(glyph(&idle), "◐");
        assert_eq!(
            glyph(&task(TaskState::Elsewhere)),
            "●",
            "another window's and active"
        );
        assert_eq!(glyph(&task(fin(Some(0)))), "✓");
        assert_eq!(glyph(&task(fin(Some(2)))), "✗");
        let mut stopped = task(fin(Some(129)));
        stopped.stopped_by_user = true;
        assert_eq!(glyph(&stopped), "■");
        let mut waiting = task(TaskState::Idle { since: now });
        waiting.waiting = Some("Do you want to proceed?".into());
        assert_eq!(glyph(&waiting), "◔", "its own shape, never active's");
        assert_eq!(glyph_style(&waiting, ON), ON.ask(), "the warning colour");
        let mut orphan = task(fin(None));
        orphan.orphaned = true;
        assert_eq!(glyph(&orphan), "○");
    }

    #[test]
    fn the_state_glyph_table_is_one_colour_set() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let table: Vec<(&str, &str, Style)> = STATE_GLYPHS
            .iter()
            .map(|(w, g, t)| (*w, *g, t.style(ON)))
            .collect();
        assert_eq!(
            table,
            vec![
                ("active", "●", ON.accent()),
                ("idle", "◐", ON.muted()),
                ("waiting for you", "◔", ON.ask()),
                ("stopped by you", "■", ON.muted()),
                ("completed", "✓", ON.accent()),
                ("failed", "✗", ON.deny()),
                ("interrupted", "✗", ON.ask()),
                ("orphaned", "○", ON.ask()),
            ]
        );
        // Every state word has its glyph.
        for w in crate::model::STATE_WORDS {
            assert!(STATE_GLYPHS.iter().any(|(s, _, _)| s == w), "{w}");
        }
        // The rail, the tab strip and the pane title use the same glyph.
        let t = task(fin(Some(2)));
        let card = rail_lines(&t, false, 32, false, ON);
        let rail_glyph = card[0].spans.iter().find(|s| s.content == "✗").unwrap();
        assert_eq!(rail_glyph.style.fg, ON.deny().fg);
        let tab = stage_tab(Some(&t), false, None, 60, ON);
        let tab_glyph = tab.spans.iter().find(|s| s.content == "✗").unwrap();
        assert_eq!(tab_glyph.style, rail_glyph.style);
        let legend = legend_lines(32, false, ON);
        assert_eq!(legend.len(), 4, "three state lines and the counts line");
        let states: String = legend[..3].iter().map(text).collect();
        for item in [
            "● active",
            "◐ idle",
            "◔ waiting",
            "✓ done",
            "✗ failed",
            "■ stopped",
            "○ orphaned",
        ] {
            assert!(states.contains(item), "{states}");
        }
        assert!(legend.iter().all(|l| l.width() <= 32));
        assert!(text(&legend[3]).contains("✓ allow  ✗ deny  ? ask  ⚑ flags"));
        let done = legend[1].spans.iter().find(|s| s.content == "✓").unwrap();
        assert_eq!(done.style, ON.accent(), "done is teal in the legend too");
    }

    #[test]
    fn rail_card_colours_counts_and_only_the_selected_card_has_the_bar() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Elsewhere);
        t.name = "fix the login bug".into();
        t.allow = 4;
        t.deny = 1;
        let lines = rail_lines(&t, true, 32, false, ON);
        assert!(text(&lines[0]).starts_with('▸'), "{}", text(&lines[0]));
        // One marker: the other rows keep its column blank.
        assert!(text(&lines[1]).starts_with(' ') && text(&lines[2]).starts_with(' '));
        // One count: verdicts and flags are the column's.
        assert!(!text(&lines[2]).contains('✓') && !text(&lines[2]).contains('✗'));
        for l in &lines {
            assert_eq!(l.width(), 32, "cards fill the rail width");
            assert!(
                l.spans.iter().all(|s| s.style.bg.is_some()),
                "selected card is tinted"
            );
        }
        let plain = rail_lines(&t, false, 32, false, ON);
        assert!(text(&plain[0]).starts_with(' '), "the column is reserved");
        assert!(
            plain
                .iter()
                .all(|l| l.spans.iter().all(|s| s.style.bg.is_none()))
        );
        // Line 1: the marker, the state glyph and the name; the selected
        // card's name is bold primary text (the row's first span), any
        // other's plain primary text.
        assert_eq!(text(&lines[0]).trim_end(), "▸ ● fix the login bug");
        let name_of = |lines: &[Line<'static>]| {
            lines[0]
                .spans
                .iter()
                .find(|s| s.content == "fix the login bug")
                .unwrap()
                .style
        };
        assert_eq!(name_of(&lines).fg, Some(Color::Rgb(0xe8, 0xee, 0xf5)));
        assert!(name_of(&lines).add_modifier.contains(Modifier::BOLD));
        assert!(!name_of(&plain).add_modifier.contains(Modifier::BOLD));
        assert_eq!(name_of(&plain).fg, Some(Color::Rgb(0xe8, 0xee, 0xf5)));
        assert_eq!(
            lines[0].spans[0].style.fg,
            ON.text().fg,
            "the selected marker is the text tone"
        );
        // Line 2: the engine in its colour, then model and zone; another
        // window's agent is tagged, never `elsewhere`.
        let l2 = text(&lines[1]);
        assert!(
            l2.contains("Claude Code ·") && l2.contains("other window"),
            "{l2}"
        );
        assert!(!l2.contains("elsewhere"), "{l2}");
        let engine = lines[1]
            .spans
            .iter()
            .find(|s| s.content == "Claude Code")
            .unwrap();
        assert_eq!(
            engine.style.fg,
            Some(Color::Rgb(0xb4, 0xc0, 0xcc)),
            "engine names are grey"
        );
        // A Done card says how it ended and how long ago.
        let here = task(fin(Some(0)));
        let lines = rail_lines(&here, false, 40, false, ON);
        assert!(
            text(&lines[1]).contains("completed · just now · Claude Code")
                && !text(&lines[1]).contains("spend"),
            "{}",
            text(&lines[1])
        );
    }

    #[test]
    fn compact_rail_cards_fit_twenty_columns_without_cutting_words() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Idle {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::OpenCode;
        t.name = "docs".into();
        t.waiting = Some("Do you want to proceed?".into());
        t.allow = 12;
        t.tool_calls = 12;
        let lines = rail_lines(&t, true, 20, true, ON);
        for l in &lines {
            assert_eq!(l.width(), 20, "{}", text(l));
            assert!(!text(l).contains('…'), "{}", text(l));
        }
        assert_eq!(text(&lines[0]).trim_end(), "▸◔ docs");
        // No room for the engine: it goes before the state word is cut.
        assert!(
            text(&lines[1]).contains("waiting for you") && !text(&lines[1]).contains("obs"),
            "{}",
            text(&lines[1])
        );
        assert!(
            text(&lines[2]).contains("12 recorded"),
            "{}",
            text(&lines[2])
        );
        assert!(
            !text(&lines[1]).contains("claude"),
            "no model in compact mode"
        );
        let legend = legend_lines(20, true, ON);
        assert_eq!(legend.len(), 2);
        let words: String = legend.iter().map(text).collect();
        for w in ["● active", "◐ idle", "✓ done", "✗ failed"] {
            assert!(words.contains(w), "{words}");
        }
        assert!(
            legend
                .iter()
                .all(|l| l.width() <= 20 && !text(l).contains('…'))
        );
    }

    #[test]
    fn rail_cards_never_exceed_the_rail_width() {
        let mut t = task(TaskState::Elsewhere);
        t.allow = 123;
        t.deny = 45;
        t.ask = 6;
        t.model = "a-very-long-model-name-that-goes-on".into();
        for l in rail_lines(&t, true, 32, false, ON) {
            assert!(l.width() <= 32, "{}", text(&l));
        }
    }

    #[test]
    fn fit_parts_drops_then_cuts_on_word_boundaries() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let parts = vec![
            ("claude-code".to_string(), Style::default()),
            ("claude".to_string(), Style::default()),
            ("waiting for you".to_string(), Style::default()),
            ("$0.02".to_string(), Style::default()),
        ];
        let all = fit_parts(&parts, &[3, 1], 60);
        let s: String = all.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s, "claude-code · claude · waiting for you · $0.02");
        // Spend goes first, then the model.
        let s: String = fit_parts(&parts, &[3, 1], 40)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(s, "claude-code · claude · waiting for you");
        let s: String = fit_parts(&parts, &[3, 1], 30)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(s, "claude-code · waiting for you");
        // Still too wide: cut on a word, ellipsis at the end.
        let s: String = fit_parts(&parts, &[3, 1], 24)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(s, "claude-code · waiting…");
        assert!(s.width() <= 24);
    }

    #[test]
    fn a_named_destination_reads_as_named_and_a_connected_one_does_not() {
        let dest = |source| {
            watch_row(&ev(EventKind::NetworkDestination {
                host: "example.com".into(),
                port: 443,
                initiator: "bash".into(),
                source,
            }))
            .unwrap()
            .subject
        };
        assert_eq!(
            dest(govrun_core::DestSource::Named),
            "example.com:443 (named)"
        );
        assert_eq!(dest(govrun_core::DestSource::Connected), "example.com:443");
    }

    #[test]
    fn a_local_destination_reads_as_local() {
        for (host, source) in [
            ("127.0.0.1", govrun_core::DestSource::Named),
            ("localhost", govrun_core::DestSource::Connected),
            ("::1", govrun_core::DestSource::Named),
        ] {
            let row = watch_row(&ev(EventKind::NetworkDestination {
                host: host.into(),
                port: 8766,
                initiator: "mcp".into(),
                source,
            }))
            .unwrap();
            assert_eq!(row.subject, format!("{host}:8766 (local)"));
        }
    }

    #[test]
    fn watch_rows_match_the_app_wording() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let tool = watch_row(&ev(EventKind::ToolCall {
            tool: "Bash".into(),
            command: Some("ls -la".into()),
            paths: vec![],
            exit_code: None,
            bytes_returned: 0,
            error: None,
        }))
        .unwrap();
        assert_eq!((tool.kind, tool.subject.as_str()), ("tool", "Bash  ls -la"));
        assert_eq!(
            tool.outcome, "ran",
            "no verdict: it ran, nothing allowed it"
        );
        assert_eq!(tool.tone, Tone::Neutral);

        let deny = watch_row(&ev(EventKind::Verdict {
            tool: "Write".into(),
            verdict: VerdictKind::Deny,
            rule: Some("Guard\x1b[31m".into()),
            reason: None,
        }))
        .unwrap();
        assert_eq!(deny.kind, "verdict");
        assert_eq!(deny.subject, "Write");
        assert_eq!(deny.tone, Tone::Deny);
        assert!(
            deny.outcome.starts_with("✗ deny  Guard"),
            "{}",
            deny.outcome
        );
        assert!(!deny.outcome.contains('\x1b'));

        let flag = watch_row(&ev(EventKind::Flag {
            severity: Severity::High,
            rule: "secrets".into(),
            what: "possible secret in tool output".into(),
            where_to: None,
        }))
        .unwrap();
        assert_eq!(flag.kind, "flag");
        assert_eq!(flag.outcome, "⚑ high  secrets");
        assert_eq!(flag.tone, Tone::Severity(Severity::High));

        let spend = watch_row(&ev(EventKind::ModelCall {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            provider: "anthropic".into(),
            route: None,
            model: "claude".into(),
            input_tokens: 10,
            output_tokens: 5,
            cost_usd: 0.0123,
            latency_ms: 1,
            context_files: vec![],
        }))
        .unwrap();
        assert_eq!(spend.kind, "spend");
        assert_eq!(
            spend.outcome,
            govrun_core::money::usd_text_f64(0.0123),
            "the one spend formatter"
        );
        assert_eq!(spend.outcome, "$0.01");

        let line = watch_line(&deny, 60, ON);
        assert!(line.width() <= 60);
        let outcome = line.spans.last().unwrap();
        assert_eq!(outcome.style.fg, ON.deny().fg);
        let kind = &line.spans[1];
        assert!(kind.content.starts_with("verdict"));
        assert!(watch_header(60, ON).width() <= 60);
        assert!(text(&watch_header(60, ON)).contains("Outcome"));
    }

    #[test]
    fn fit_truncates_wide_text_by_columns() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        assert_eq!(fit("abc", 5), "abc");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("日本語テキスト", 5).width(), 5);
        assert_eq!(fit("a\x1bb", 5), "a\u{FFFD}b");
        // Sentences end on a word, a lone token where it must.
        assert_eq!(
            fit("a new task shows here once it starts", 20),
            "a new task shows…"
        );
        assert_eq!(fit("opencode/big-pickle", 10), "opencode/…");
        assert_eq!(fit("one two", 5), "one…");
    }

    #[test]
    fn the_header_is_name_version_model_mode_and_only_the_waiting_pill() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let focus = Some(("claude-sonnet-5", "observed"));
        for width in [80usize, 100, 140] {
            let h = header_line("0.1.0", focus, 0, width, ON);
            assert_eq!(h.width(), width, "header fills exactly {width}");
            let s = text(&h);
            assert_eq!(
                s.trim_end(),
                " ◆ GovRun Launcher 0.1.0    claude-sonnet-5  observed",
                "{width}"
            );
            // Nothing else: no phrase, no byline, no app state, no
            // counts, no key hint.
            for gone in ["by SecureVector", "standalone", "running", "? keys"] {
                assert!(!s.contains(gone), "{gone}: {s}");
            }
            assert!(h.spans.iter().all(|s| s.style.bg.is_none()), "no fill");
        }
        let h = header_line("0.1.0", focus, 0, 140, ON);
        let name = h.spans.iter().find(|s| s.content == "GovRun").unwrap();
        assert_eq!(name.style.fg, ON.text().fg);
        assert!(name.style.add_modifier.contains(Modifier::BOLD));
        let model = h
            .spans
            .iter()
            .find(|s| s.content == "claude-sonnet-5")
            .unwrap();
        assert_eq!(model.style.fg, Some(Color::Rgb(0xb4, 0xc0, 0xcc)));
        assert!(!model.style.add_modifier.contains(Modifier::BOLD));
        // No agent focused: the name and version alone.
        assert_eq!(
            text(&header_line("0.1.0", None, 0, 80, ON)).trim_end(),
            " ◆ GovRun Launcher 0.1.0"
        );
        // `Launcher` in the secondary colour; it goes after the version
        // and before the mode on narrow headers.
        let l = h.spans.iter().find(|s| s.content == " Launcher").unwrap();
        assert_eq!(l.style.fg, ON.secondary().fg);
        assert_eq!(
            text(&header_line("0.1.0", focus, 0, 40, ON)).trim_end(),
            " ◆ GovRun    claude-sonnet-5  observed"
        );
        assert_eq!(
            text(&header_line("0.1.0", focus, 0, 48, ON)).trim_end(),
            " ◆ GovRun Launcher    claude-sonnet-5  observed"
        );
        // The waiting pill at the right edge, the one filled span; narrow
        // headers drop the version, then the mode, then the model, never
        // the pill.
        let w = header_line("0.1.0", focus, 1, 140, ON);
        let s = text(&w);
        assert!(s.trim_end().ends_with("1 waiting"), "{s}");
        let pill = w
            .spans
            .iter()
            .find(|s| s.content.contains("1 waiting"))
            .unwrap();
        assert_eq!(pill.style.bg, None, "a word, no fill");
        assert_eq!(pill.style.fg, ON.ask().fg);
        for (width, has_model, has_mode) in
            [(52usize, true, true), (40, true, false), (30, false, false)]
        {
            let s = text(&header_line("0.1.0", focus, 1, width, ON));
            assert!(s.contains("1 waiting"), "{width}: {s}");
            assert_eq!(s.contains("claude-sonnet-5"), has_model, "{width}: {s}");
            assert_eq!(s.contains("observed"), has_mode, "{width}: {s}");
        }
        assert_eq!(
            counts_text(Counts {
                running: 1,
                done: 0,
                waiting: 0
            }),
            "1 running · 0 done"
        );
    }

    #[test]
    fn governance_block_has_the_app_sections_in_order() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.tool_calls = 12;
        t.allow = 11;
        t.deny = 1;
        t.ask = 1;
        t.spend_usd = 0.02;
        t.model_calls = 3;
        t.enforced = Some(true);
        t.events.push(ev(EventKind::ToolCall {
            tool: "Bash".into(),
            command: Some("ls".into()),
            paths: vec![],
            exit_code: Some(0),
            bytes_returned: 0,
            error: None,
        }));
        t.events.push(ev(EventKind::Verdict {
            tool: "Write".into(),
            verdict: VerdictKind::Deny,
            rule: Some("Guard".into()),
            reason: None,
        }));
        t.events.push(ev(EventKind::Verdict {
            tool: "Edit".into(),
            verdict: VerdictKind::Ask,
            rule: None,
            reason: None,
        }));
        t.events.push(ev(EventKind::NetworkDestination {
            host: "api.example".into(),
            port: 443,
            initiator: "curl".into(),
            source: Default::default(),
        }));
        let lines = governance_lines(&t, true, 100, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(
            texts[0].contains("12 checked · 1 blocked · 1 waiting for you"),
            "{}",
            texts[0]
        );
        assert!(texts[0].contains("enforced"));
        let idx = |label: &str| {
            texts
                .iter()
                .position(|l| l.contains(label))
                .unwrap_or_else(|| panic!("{label} missing: {texts:?}"))
        };
        let (c, tc, e, a) = (
            idx("Context & Cost"),
            idx("Tool Calls (12)"),
            idx("Egress (1)"),
            idx("Approval Inbox (1)"),
        );
        assert!(c < tc && tc < e && e < a, "{texts:?}");
        assert!(texts[c].contains("claude · $0.02 · 3 model calls"));
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Block") && l.contains("Guard")),
            "{texts:?}"
        );
        assert!(texts[e].contains("1 destination reached · 0 blocked"));
        assert!(texts[a].contains("approve in the SecureVector app"));
        // No blank rows between the sections.
        assert!(texts.iter().all(|l| !l.trim().is_empty()), "{texts:?}");
        for l in &lines {
            assert!(l.width() <= 100, "{}", text(l));
        }
        let block = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains("Block"))
            .unwrap();
        assert_eq!(block.style.fg, ON.fg(theme::DANGER).fg);
        assert_ne!(
            block.style.bg,
            Some(Color::Rgb(0xf5, 0x9e, 0x0b)),
            "not filled"
        );
        let ask = lines[a].spans.last().unwrap();
        assert_eq!(ask.style.fg, Some(Color::Rgb(0xf5, 0x9e, 0x0b)));

        // Singular, unknown spend, and a harness prompt in the inbox.
        let mut one = task(TaskState::Idle {
            since: std::time::Instant::now(),
        });
        one.tool_calls = 1;
        one.waiting = Some("Do you want to proceed?".into());
        let lines = governance_lines(&one, false, 100, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(
            texts[0].contains("1 recorded · 1 waiting for you"),
            "{}",
            texts[0]
        );
        assert!(texts[0].contains("watch only"));
        assert!(texts[1].contains(SPEND_NOT_REPORTED), "{}", texts[1]);
        assert!(!texts.iter().any(|l| l.contains("n/a")), "{texts:?}");
        assert!(
            texts
                .iter()
                .any(|l| l.contains("harness prompt: Do you want to proceed?")),
            "{texts:?}"
        );

        // Standalone with nothing waiting: a session line instead of the inbox.
        let quiet = task(fin(Some(0)));
        let alone = governance_lines(&quiet, false, 100, false, ON);
        assert!(alone.iter().any(|l| text(l).contains("Session")));
        let collapsed = governance_lines(&t, true, 90, true, ON);
        assert_eq!(collapsed.len(), 1);
        assert!(text(&collapsed[0]).contains("12 checked"));
        assert!(collapsed[0].width() <= 90);
        assert!(
            !text(&collapsed[0]).contains('…'),
            "{}",
            text(&collapsed[0])
        );
    }

    #[test]
    fn pane_strips_never_cut_a_word() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::OpenCode;
        t.name = "docs pass".into();
        t.model = "opencode/big-pickle".into();
        t.tool_calls = 7;
        t.deny = 2;
        t.enforced = Some(true);
        let wide = text(&stage_tab(Some(&t), true, None, 80, ON));
        assert!(
            wide.contains("● docs pass · OpenCode · active") && !wide.contains("big-pickle"),
            "{wide}"
        );
        let narrow = stage_tab(Some(&t), false, None, 30, ON);
        let s = text(&narrow);
        assert!(narrow.width() <= 30, "{s}");
        assert!(s.contains("active"), "state word kept: {s}");
        assert!(s.contains("docs pass"), "the name kept: {s}");
        assert!(!s.contains("big-pickle"), "the model goes first: {s}");
        let (left, right) = pane_foot(&t, std::path::Path::new("/tmp/proj"), Some("main*"), 80, ON);
        let l = text(&left);
        // The foot is `<branch> · <elapsed>`: no folder, engine, model or
        // state word (the title and the rail have them).
        assert!(
            l.starts_with(" main* · ")
                && !l.contains("/tmp/proj")
                && !l.contains("OpenCode")
                && !l.contains("active"),
            "{l}"
        );
        // The count is not in the foot (the status line and the column
        // carry it): the zone word alone, in full where it fits.
        assert_eq!(
            text(&right),
            " approvals on ",
            "full zone word where it fits: {}",
            text(&right)
        );
        t.enforced = Some(false);
        let (left, right) = pane_foot(&t, std::path::Path::new("/tmp/proj"), Some("main"), 40, ON);
        assert!(
            !text(&right).contains("recorded") && !text(&right).contains("block"),
            "never a count in the foot: {}",
            text(&right)
        );
        let l = text(&left);
        assert!(left.width() + right.width() <= 40, "{l} | {}", text(&right));
        assert!(l.starts_with(" main · "), "{l}");
        // A narrow foot keeps the branch and the time; the chip goes
        // before the time does.
        t.enforced = Some(true);
        let (left, right) = pane_foot(&t, std::path::Path::new("/w/x"), Some("main* ↑1"), 14, ON);
        let l = text(&left);
        assert!(left.width() + right.width() <= 14, "{l} | {}", text(&right));
        assert!(l.contains(&elapsed_text(&t)), "the time stays: {l}");
        assert!(
            !text(&right).contains("·  "),
            "never a double space: {}",
            text(&right)
        );
        t.enforced = Some(false);
        let (left, right) = pane_foot(&t, std::path::Path::new("/tmp/proj"), Some("main"), 70, ON);
        assert!(text(&left).contains("main"), "{}", text(&left));
        assert!(text(&right).contains("watch only"), "{}", text(&right));
    }

    #[test]
    fn a_stopped_split_foot_keeps_the_duration_and_twins_paint_the_same_gap() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let start = Utc::now() - chrono::Duration::seconds(300);
        let stopped = |model: &str| {
            let mut t = task(fin(Some(129)));
            t.stopped_by_user = true;
            t.started_at = Some(start);
            t.finished_at = Some(start + chrono::Duration::seconds(74));
            t.tool_calls = 1;
            t.model = model.into();
            t
        };
        let t = stopped("claude");
        // A split pane (about 40 columns inside): the duration stays; the
        // state word is the title's.
        let (left, right) = pane_foot(&t, std::path::Path::new("/tmp/p"), None, 40, ON);
        let l = text(&left);
        assert!(l.contains("01:14"), "{l} | {}", text(&right));
        assert!(!l.contains("stopped by you"), "{l} | {}", text(&right));
        // The zone word alone on the right: never a count.
        assert!(
            text(&right).contains("watch only") && !text(&right).contains("recorded"),
            "{}",
            text(&right)
        );
        // Twins whose left labels differ by 1 and 2 cells: the rows are the
        // same width, spaces fill the gap, no border dash shows through.
        let rows: Vec<String> = ["/tmp/p", "/tmp/pq", "/tmp/pqr"]
            .iter()
            .map(|cwd| text(&pane_foot_line(&t, std::path::Path::new(cwd), None, 60, ON)))
            .collect();
        for r in &rows {
            assert_eq!(r.width(), 60, "{r}");
            assert!(!r.contains('─'), "{r}");
        }
        let right_of = |r: &str| r[r.find(" watch only").unwrap()..].to_string();
        assert_eq!(right_of(&rows[0]), right_of(&rows[1]));
        assert_eq!(right_of(&rows[0]), right_of(&rows[2]));
    }

    #[test]
    fn footer_drops_low_priority_hints_and_keeps_quit() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let ctx = crate::test_support::context();
        let mut app = App::new(ctx, (20, 60));
        app.inspector_tab = InspectorTab::Watch;
        let wide = text(&footer_line(&app, 120));
        // Four hints: the others still work and `?` lists them.
        assert_eq!(wide.trim(), "n new  x stop  ? keys  q quit");
        let narrow = footer_line(&app, 40);
        let s = text(&narrow);
        assert!(narrow.width() <= 40, "{s}");
        assert!(s.contains("q quit") && s.contains("n new"), "{s}");
        assert!(!s.contains("governance"), "{s}");
        assert!(!s.contains('…'), "{s}");
        app.inspector_tab = InspectorTab::Governance;
        let s = text(&footer_line(&app, 120));
        assert!(!s.contains("watch") && !s.contains("done"), "{s}");
    }

    #[test]
    fn the_footer_says_the_mode() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.name = "fix login".into();
        t.screen = Some(std::sync::Arc::new(std::sync::Mutex::new(
            vt100::Parser::new(10, 40, 0),
        )));
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id)];
        app.selected = Some(id);
        let govrun = text(&footer_line(&app, 140));
        // The focused agent's `model · mode` left, the hints right.
        assert!(govrun.starts_with(" claude · watch only  "), "{govrun}");
        assert!(
            govrun.trim_end().ends_with("n new  x stop  ? keys  q quit"),
            "{govrun}"
        );
        assert_eq!(govrun.width(), 140);
        // A native harness tile says it in its own footer: not repeated.
        app.tasks[0].engine = EngineId::Native;
        let native = text(&footer_line(&app, 140));
        assert!(native.starts_with(" n new  x stop"), "{native}");
        assert!(!native.contains("observed"), "{native}");
        assert!(!govrun.contains("Enter to type"), "{govrun}");
        app.typing = true;
        let typing = text(&footer_line(&app, 140));
        assert_eq!(typing.trim(), "typing into fix login · Ctrl-G agents");
        assert!(!typing.contains("GovRun"), "{typing}");
    }

    #[test]
    fn summary_pane_uses_the_app_wording() {
        let mut t = task(TaskState::Elsewhere);
        t.tool_calls = 3;
        let lines = summary_lines(&t, true, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(
            texts
                .iter()
                .any(|l| l.contains("running in another launcher window · live feed only")),
            "{texts:?}"
        );
        assert!(texts.iter().any(|l| l.contains("State")));
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Governance") && l.contains("watch only"))
        );
        let mut done = task(fin(Some(129)));
        done.stopped_by_user = true;
        done.tool_calls = 1;
        let texts: Vec<String> = summary_lines(&done, true, ON).iter().map(text).collect();
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Tools") && l.trim_end().ends_with("Tools        1 recorded")),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|l| l.contains("stopped by you")),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|l| l.contains("failed")), "{texts:?}");
    }

    #[test]
    fn the_rail_lists_subagents_under_their_parent_capped_at_four() {
        let ctx = crate::test_support::context();
        let mut app = App::new(ctx, (20, 60));
        let mut parent = task(TaskState::Elsewhere);
        parent.name = "lead".into();
        let mut kids = Vec::new();
        for i in 0..6 {
            let id = Uuid::new_v4();
            parent.events.push(ev(EventKind::SubagentSpawned {
                child_task_id: id,
                engine: govrun_core::EngineId::Native,
                model: "m".into(),
            }));
            kids.push(id);
            // The first two have records of their own; the rest do not yet.
            if i < 2 {
                let mut c = task(if i == 0 {
                    TaskState::Elsewhere
                } else {
                    fin(Some(0))
                });
                c.id = id;
                c.name = format!("helper {i}");
                app.tasks.push(c);
            }
        }
        app.tasks.push(parent);
        let order = app.order();
        assert_eq!(order.len(), 1, "subagents have no card of their own");
        let (lines, _, starts) = rail_block(&app, &order, 32, true, ON);
        assert_eq!(starts.len(), 1);
        let texts: Vec<String> = lines.iter().map(text).collect();
        let at = texts.iter().position(|l| l.contains("lead")).unwrap();
        // The card's two rows (nothing counted, so no third), then the
        // subagents one level in.
        let rows: Vec<&str> = texts[at + 2..at + 7].iter().map(|s| s.trim_end()).collect();
        let active = crate::model::state_word(&app.tasks[0]);
        assert_eq!(
            rows,
            [
                format!("      helper 0 · {active}").as_str(),
                "      helper 1 · completed",
                "      subagent · started",
                "      subagent · started",
                "      +2 more",
            ]
        );
        assert!(texts[at + 7].trim().is_empty(), "then the blank row");
        assert!(lines.iter().all(|l| l.width() <= 32));
        // Narrow: still one row each, never wider than the rail.
        let (small, _, _) = rail_block(&app, &order, 20, true, ON);
        assert!(small.iter().all(|l| l.width() <= 20));
    }

    #[test]
    fn a_running_subagent_of_a_collapsed_parent_keeps_its_own_card() {
        let ctx = crate::test_support::context();
        let mut app = App::new(ctx, (20, 60));
        let mut parent = task(fin(Some(0)));
        parent.name = "lead".into();
        let mut child = task(TaskState::Elsewhere);
        child.name = "helper".into();
        parent.events.push(ev(EventKind::SubagentSpawned {
            child_task_id: child.id,
            engine: govrun_core::EngineId::Native,
            model: "m".into(),
        }));
        let child_id = child.id;
        app.tasks.push(parent);
        app.tasks.push(child);
        // DONE collapsed (an agent runs): the child is its own card.
        assert!(!app.history_expanded());
        let order = app.order();
        assert!(order.iter().any(|&i| app.tasks[i].id == child_id));
        let (lines, _, _) = rail_block(&app, &order, 32, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(texts.iter().any(|l| l.contains("helper")), "{texts:?}");
        // DONE open: the parent's card is drawn, the child is a row under it.
        app.history_open = Some(true);
        let order = app.order();
        assert!(!order.iter().any(|&i| app.tasks[i].id == child_id));
        let (lines, _, _) = rail_block(&app, &order, 32, true, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert_eq!(
            texts.iter().filter(|l| l.contains("helper")).count(),
            1,
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|l| l.trim_start().starts_with("helper · ")),
            "{texts:?}"
        );
    }

    #[test]
    fn done_collapses_to_one_header_row_and_expands_below_the_agents() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let ctx = crate::test_support::context();
        let mut app = App::new(ctx, (20, 60));
        for i in 0..8 {
            let mut t = task(fin(Some(0)));
            t.seq = i;
            t.name = format!("done {i}");
            app.tasks.push(t);
        }
        // Nothing running: the rail would be empty, so DONE opens.
        assert!(app.history_expanded());
        let mut run = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        run.seq = 99;
        run.name = "live one".into();
        app.tasks.push(run);
        let mut other = task(TaskState::Elsewhere);
        other.name = "their one".into();
        app.tasks.push(other);
        assert!(!app.history_expanded(), "collapsed while an agent runs");
        let order = app.order();
        let (lines, _, _) = rail_block(&app, &order, 32, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(
            texts.iter().any(|l| l.trim() == "2 running · 8 done"),
            "{texts:?}"
        );
        assert!(
            !texts
                .iter()
                .any(|l| l.contains("Running") || l.contains("Elsewhere") || l.contains("History")),
            "two sections, not three: {texts:?}"
        );
        let live_at = texts.iter().position(|l| l.contains("live one")).unwrap();
        let other_at = texts.iter().position(|l| l.contains("their one")).unwrap();
        assert!(live_at < other_at, "this window's first");
        assert!(texts[other_at + 1].contains("other window"), "{texts:?}");
        assert!(texts.iter().any(|l| l.contains("Done (8) ▸")), "{texts:?}");
        assert!(!texts.iter().any(|l| l.contains("done 3")), "collapsed");
        assert!(
            !texts.iter().any(|l| l.contains("Agents")),
            "the frame's title says Agents, never a row: {texts:?}"
        );
        let agents_at = texts.iter().position(|l| l.contains("running")).unwrap();
        let done_at = texts.iter().position(|l| l.contains("Done")).unwrap();
        assert!(agents_at < done_at, "Done sits at the bottom");
        let (all, _, starts) = rail_block(&app, &order, 32, true, ON);
        let texts: Vec<String> = all.iter().map(text).collect();
        assert!(texts.iter().any(|l| l.contains("Done (8) ▾")), "{texts:?}");
        assert_eq!(starts.len(), 10);
        // The same at the compact width, full heading words.
        let (small, _, _) = rail_block(&app, &order, 20, false, ON);
        let texts: Vec<String> = small.iter().map(text).collect();
        assert!(
            texts.iter().any(|l| l.trim() == "2 running · 8 done"),
            "{texts:?}"
        );
        assert!(texts.iter().any(|l| l.contains("Done (8) ▸")), "{texts:?}");
        assert!(small.iter().all(|l| l.width() <= 20));
        // Overflow: the window ends in `… N more`.
        let win = rail_window(all, None, &starts, 12, 32, ON);
        assert_eq!(win.len(), 12);
        assert!(text(&win[11]).contains("more"), "{}", text(&win[11]));
        assert!(!text(&win[11]).contains("Ctrl-G"), "{}", text(&win[11]));
    }

    #[test]
    fn two_workspaces_group_the_agents_under_headings() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mk = |name: &str, cwd: &str, state: TaskState, seq: u64| {
            let mut t = task(state);
            t.name = name.into();
            t.cwd = PathBuf::from(cwd);
            t.branch = Some("main".into());
            t.seq = seq;
            t
        };
        let now = std::time::Instant::now();
        app.tasks
            .push(mk("a1", "/w/shop", TaskState::Running { since: now }, 0));
        app.tasks.push(mk("b1", "/w/blog", TaskState::Elsewhere, 0));
        app.tasks
            .push(mk("a2", "/w/shop", TaskState::Running { since: now }, 1));
        app.tasks.push(mk("old", "/w/zzz", fin(Some(0)), 0));
        let order = app.order();
        let (lines, _, starts) = rail_block(&app, &order, 32, true, ON);
        let texts: Vec<String> = lines
            .iter()
            .map(|l| text(l).trim_end().to_string())
            .collect();
        let at = |s: &str| {
            texts
                .iter()
                .position(|l| l == s)
                .unwrap_or_else(|| panic!("{s}: {texts:?}"))
        };
        let shop = at(" shop · main");
        let blog = at(" blog · main");
        assert!(shop < blog);
        let a1 = texts.iter().position(|l| l.contains("a1")).unwrap();
        let a2 = texts.iter().position(|l| l.contains("a2")).unwrap();
        let b1 = texts.iter().position(|l| l.contains("b1")).unwrap();
        assert!(shop < a1 && a1 < a2 && a2 < blog && blog < b1, "{texts:?}");
        assert!(
            !texts.iter().any(|l| l.contains("zzz")),
            "Done is not grouped: {texts:?}"
        );
        // j/k walk the cards in the order they show; headings are skipped.
        let names: Vec<&str> = order.iter().map(|&i| app.tasks[i].name.as_str()).collect();
        assert_eq!(names, ["a1", "a2", "b1", "old"]);
        assert_eq!(starts.len(), 4);
        let heading = lines[shop].spans[1].style;
        assert_eq!(heading, ON.secondary(), "headings in secondary text");

        // One workspace: its heading still shows (the branch reads
        // there), once, over its agents.
        app.tasks.retain(|t| t.name != "b1");
        let order = app.order();
        let (lines, _, _) = rail_block(&app, &order, 32, true, ON);
        let n = lines
            .iter()
            .filter(|l| text(l).contains("shop · main"))
            .count();
        assert_eq!(n, 1);
    }

    #[test]
    fn no_color_keeps_the_text_and_drops_every_colour() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Elsewhere);
        t.deny = 2;
        let on = rail_lines(&t, true, 32, false, ON);
        let off = rail_lines(&t, true, 32, false, OFF);
        for (a, b) in on.iter().zip(off.iter()) {
            assert_eq!(text(a), text(b));
            assert!(
                b.spans
                    .iter()
                    .all(|s| s.style.fg.is_none() && s.style.bg.is_none())
            );
        }
        assert!(
            text(&off[0]).starts_with('▸'),
            "plain marker without colour"
        );
        let h = header_line("0.1.0", Some(("claude", "observed")), 1, 80, OFF);
        assert!(
            h.spans
                .iter()
                .all(|s| s.style.fg.is_none() && s.style.bg.is_none())
        );
        let lines = governance_lines(&t, true, 100, false, OFF);
        for l in &lines {
            assert!(
                l.spans
                    .iter()
                    .all(|s| s.style.fg.is_none() && s.style.bg.is_none())
            );
        }
        // The mode word is plain text, with or without colour.
        assert!(
            text(&lines[0]).trim_end().ends_with(" watch only") && !text(&lines[0]).contains('['),
            "the mode word as text: {}",
            text(&lines[0])
        );
        assert!(help_lines(64, false, OFF).len() > 8);
    }

    #[test]
    fn card_detail_names_the_engine_then_model_and_zone() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = govrun_core::EngineId::OpenCode;
        t.model = "opencode/big-pickle".into();
        let joined = |spans: Vec<Span<'static>>| -> String {
            spans.iter().map(|s| s.content.as_ref()).collect()
        };
        assert_eq!(
            joined(card_detail(&t, 42, false, ON)),
            "OpenCode · active · opencode/big-pickle"
        );
        let narrow = joined(card_detail(&t, 20, false, ON));
        assert_eq!(narrow, "OpenCode · active", "the model goes first");
        let engine = card_detail(&t, 42, false, ON)[0].clone();
        assert_eq!(
            engine.style,
            ON.engine(t.engine),
            "the engine in its colour"
        );
        // Another window's agent says so, in muted text.
        t.state = TaskState::Elsewhere;
        let other = joined(card_detail(&t, 42, false, ON));
        assert!(other.ends_with("other window"), "{other}");
        assert!(!other.contains("elsewhere"), "{other}");
        let tight = joined(card_detail(&t, 28, false, ON));
        assert_eq!(tight, "OpenCode · other window");
        assert_eq!(joined(card_detail(&t, 17, true, ON)), "other window");
        t.state = TaskState::Running {
            since: std::time::Instant::now(),
        };
        assert_eq!(joined(card_detail(&t, 17, true, ON)), "OpenCode · active");
        assert_eq!(joined(card_detail(&t, 12, true, ON)), "active");
    }

    #[test]
    fn welcome_hints_pick_a_form_that_fits() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for w in [20usize, 40, 60, 120] {
            let line = Line::from(welcome_hints(w, ON));
            assert!(line.width() <= w, "{w}: {}", text(&line));
            assert!(!text(&line).contains('…'));
            assert!(
                !text(&line).contains("Ctrl-G"),
                "no chords: {}",
                text(&line)
            );
        }
        let full = "Enter launches · Esc closes the form · ? shows every key";
        assert!(text(&Line::from(welcome_hints(120, ON))).contains(full));
        // The home panel at 80x24 is 59 columns: the same wording.
        assert!(text(&Line::from(welcome_hints(59, ON))).contains(full));
        assert!(
            text(&Line::from(welcome_hints(40, ON)))
                .contains("Enter launches · Esc closes · ? keys")
        );
    }

    #[test]
    fn stage_tabs_never_cut_a_word_and_mark_focus_and_zoom() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Idle {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::OpenCode;
        t.name = "fix login".into();
        t.model = "opencode/big-pickle".into();
        t.waiting = Some("Allow once".into());
        for w in (8..=70).step_by(3) {
            for zoom in [None, Some((1, 2))] {
                let tab = stage_tab(Some(&t), true, zoom, w, ON);
                let s = text(&tab);
                assert!(tab.width() <= w.max(4), "{w}: {s}");
                let full = "─ ◔ fix login · OpenCode · opencode/big-pickle · waiting for you · zoomed 1/2 ";
                for word in s.split([' ', '·']).filter(|x| !x.is_empty()) {
                    let word = word.trim_end_matches('…');
                    assert!(full.contains(word), "{w}: cut word {word:?} in {s:?}");
                }
            }
        }
        let zoomed = text(&stage_tab(Some(&t), true, Some((1, 2)), 80, ON));
        assert!(zoomed.contains("zoomed 1/2"), "{zoomed}");
        let tab = stage_tab(Some(&t), true, None, 80, ON);
        let name = tab.spans.iter().find(|s| s.content == "fix login").unwrap();
        assert!(name.style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(name.style.fg, ON.text().fg, "focused in the text tone");
        let bar = &tab.spans[0];
        assert_eq!(bar.content, "─ ", "the title continues the border");
        assert_eq!(
            bar.style,
            ON.border_focus(),
            "in the focused border's colour"
        );
        let engine = tab.spans.iter().find(|s| s.content == "OpenCode").unwrap();
        assert_eq!(
            engine.style.fg,
            Some(Color::Rgb(0xb4, 0xc0, 0xcc)),
            "the engine name is grey, like the chrome"
        );
        let glyph = &tab.spans[1];
        assert_eq!((glyph.content.as_ref(), glyph.style), ("◔", ON.ask()));
        let off = stage_tab(Some(&t), false, None, 80, ON);
        let name = off.spans.iter().find(|s| s.content == "fix login").unwrap();
        assert!(!name.style.add_modifier.contains(Modifier::UNDERLINED));
        t.waiting = None;
        let zero = governance_lines(&t, false, 100, false, ON);
        assert!(
            text(&zero[0]).trim_start().starts_with("0 recorded ")
                && !text(&zero[0]).contains("waiting"),
            "{}",
            text(&zero[0])
        );
    }

    #[test]
    fn line_one_is_the_state_glyph_and_the_name() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Idle {
            since: std::time::Instant::now(),
        });
        t.name = "a rather long agent name that will not fit".into();
        t.waiting = Some("Yes, I trust this folder".into());
        let lines = rail_lines(&t, true, 32, false, ON);
        for l in &lines {
            assert!(l.width() <= 32);
        }
        assert_eq!(text(&lines[0]).trim_end(), "▸ ◔ a rather long agent name…");
        assert!(
            text(&lines[1]).contains("waiting for you") && !text(&lines[1]).contains('…'),
            "{}",
            text(&lines[1])
        );
        let wide = rail_lines(&t, true, 40, false, ON);
        assert!(!text(&wide[1]).contains("observed"));
        let mut s = task(fin(Some(129)));
        s.stopped_by_user = true;
        s.name = "stopped one".into();
        let lines = rail_lines(&s, false, 32, false, ON);
        assert_eq!(text(&lines[0]).trim_end(), "  ■ stopped one");
    }

    #[test]
    fn inspector_tabs_and_collapsed_summary() {
        let tabs = inspector_tabs(
            InspectorTab::Governance,
            Some("claude-code"),
            Some(3),
            80,
            ON,
        );
        let s = text(&tabs);
        assert!(s.contains("Governance   Events (3)"), "{s}");
        assert!(s.trim_end().ends_with("claude-code"), "{s}");
        assert_eq!(tabs.width(), 80);
        let active = tabs
            .spans
            .iter()
            .find(|s| s.content == "Governance")
            .unwrap();
        assert!(active.style.add_modifier.contains(Modifier::UNDERLINED));
        let watch = inspector_tabs(InspectorTab::Watch, None, None, 80, ON);
        assert!(text(&watch).contains("Events"));
        assert!(!text(&watch).contains("Watch"));
        let other = watch
            .spans
            .iter()
            .find(|s| s.content == "Governance")
            .unwrap();
        assert!(!other.style.add_modifier.contains(Modifier::UNDERLINED));

        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.tool_calls = 3;
        t.deny = 1;
        t.events.push(ev(EventKind::ToolCall {
            tool: "Bash".into(),
            command: Some("ls".into()),
            paths: vec![],
            exit_code: None,
            bytes_returned: 0,
            error: None,
        }));
        let s = text(&inspector_summary(&t, 100, ON));
        assert_eq!(
            s,
            " active · 3 recorded · 1 would block · egress not tracked"
        );
        let narrow = text(&inspector_summary(&t, 40, ON));
        assert_eq!(narrow, " active · 3 recorded · 1 would block");
        // An observed task with nothing denied says no blocked count.
        let empty = task(TaskState::Elsewhere);
        assert!(
            text(&inspector_summary(&empty, 100, ON))
                .ends_with(" · 0 recorded · egress not tracked"),
            "{}",
            text(&inspector_summary(&empty, 100, ON))
        );
        let mut enf = task(TaskState::Elsewhere);
        enf.enforced = Some(true);
        enf.model_calls = 2;
        enf.spend_usd = 0.25;
        assert!(
            text(&inspector_summary(&enf, 100, ON))
                .ends_with(" · 0 checked · 0 blocked · spend $0.25"),
            "{}",
            text(&inspector_summary(&enf, 100, ON))
        );
    }

    #[test]
    fn enforced_fixture_shows_amber_ask_red_block_and_the_inbox() {
        let t = crate::test_support::governed_task(true);
        let lines = governance_lines(&t, true, 110, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        // The ask and the running read are not settled: two checked.
        assert!(
            texts[0].contains("2 checked · 1 blocked · 1 waiting for you"),
            "{texts:?}"
        );
        let pill = |w: &str| {
            lines
                .iter()
                .flat_map(|l| l.spans.iter())
                .find(|s| s.content.contains(w))
                .unwrap_or_else(|| panic!("{w} missing: {texts:?}"))
                .clone()
        };
        assert_eq!(
            pill("Block").style.fg,
            ON.fg(theme::DANGER).fg,
            "the block colour"
        );
        let inbox = texts
            .iter()
            .find(|l| l.contains("Approval Inbox (1)"))
            .expect("inbox row");
        assert!(
            inbox.contains("Edit · edits need approval · approve in the SecureVector app"),
            "{inbox}"
        );
        let ask_row = tool_call_row("Edit", "ask", "edits need approval", false, ON);
        let ask = ask_row.iter().find(|s| s.content.contains("Ask")).unwrap();
        assert_eq!(ask.style.fg, Some(Color::Rgb(0xf5, 0x9e, 0x0b)));
        // The running call shows with a muted marker and no pill.
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Read") && l.contains("running")),
            "{texts:?}"
        );
        // Watch rows: the finished Bash call replaces its start, the Read
        // start still runs, the deny row is red and the ask row amber.
        let rows = watch_rows(&t);
        assert_eq!(rows.iter().filter(|r| r.outcome == "running").count(), 1);
        assert!(rows.iter().any(|r| r.tone == Tone::Deny));
        assert!(rows.iter().any(|r| r.tone == Tone::Ask));
    }

    #[test]
    fn observed_fixture_says_would_and_stays_muted() {
        let t = crate::test_support::governed_task(false);
        let lines = governance_lines(&t, false, 110, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(texts.iter().any(|l| l.contains("would block")), "{texts:?}");
        assert!(!texts.iter().any(|l| l.contains("Block")), "{texts:?}");
        let row = tool_call_row("Write", "block", "", true, ON);
        let chip = row
            .iter()
            .find(|s| s.content.contains("would block"))
            .unwrap();
        assert_eq!(chip.style.fg, Some(Color::Rgb(0x7a, 0x87, 0x97)), "muted");
        let allow = tool_call_row("Bash", "allow", "", true, ON);
        assert!(allow.iter().any(|s| s.content.contains("would allow")));
        let running = tool_call_row("Read", "running", "", false, ON);
        assert!(
            running
                .iter()
                .any(|s| s.content == "running" && s.style.bg.is_none())
        );
    }

    #[test]
    fn another_windows_pane_says_where_its_terminal_is() {
        let mut t = task(TaskState::Elsewhere);
        t.name = "their agent".into();
        let texts: Vec<String> = summary_lines(&t, true, ON).iter().map(text).collect();
        assert!(
            texts
                .iter()
                .any(|l| l.contains("terminal is in another launcher window")),
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Agent") && l.contains("their agent"))
        );
        let g = crate::test_support::governed_task(false);
        assert_eq!(files_text(&g), "not tracked");
        assert!(
            govrun_tui::files_not_tracked(&g.events),
            "the same test as the summary"
        );
        assert_eq!(files_text(&task(fin(Some(0)))), "0 changed");
        let tab = text(&stage_tab(Some(&t), true, None, 80, ON));
        assert!(tab.contains("active · other window"), "{tab}");
        assert!(!tab.contains("elsewhere"), "{tab}");
        let done: Vec<String> = summary_lines(&task(fin(Some(0))), true, ON)
            .iter()
            .map(text)
            .collect();
        assert!(done.iter().any(|l| l.contains("this agent has finished")));
    }

    #[test]
    fn compact_cards_carry_the_zone_in_full_or_not_at_all() {
        let mut t = crate::test_support::governed_task(true);
        t.enforced = Some(true);
        let lines = rail_lines(&t, false, 20, true, ON);
        assert!(!text(&lines[1]).contains("enf"), "{}", text(&lines[1]));
        let wide = rail_lines(&t, false, 28, true, ON);
        assert!(!text(&wide[1]).contains("enforced"), "{}", text(&wide[1]));
        assert!(text(&lines[2]).contains("2 checked"), "{}", text(&lines[2]));
        assert!(lines[2].width() <= 20, "{}", text(&lines[2]));
        let o = crate::test_support::governed_task(false);
        let lines = rail_lines(&o, false, 28, true, ON);
        assert!(!text(&lines[1]).contains("observed"), "{}", text(&lines[1]));
        assert!(
            text(&lines[2]).contains("2 recorded"),
            "{}",
            text(&lines[2])
        );
        let one = governance_lines(&o, false, 60, true, ON);
        assert!(text(&one[0]).contains("2 recorded"), "{}", text(&one[0]));
        assert_eq!(text(&one[0]), text(&inspector_summary(&o, 60, ON)));
    }

    #[test]
    fn elapsed_freezes_at_the_final_duration() {
        let mut t = task(fin(Some(0)));
        let start = Utc::now() - chrono::Duration::seconds(95);
        t.started_at = Some(start);
        t.finished_at = Some(start + chrono::Duration::seconds(75));
        assert_eq!(elapsed_text(&t), "01:15");
        let mut live = task(TaskState::Idle {
            since: std::time::Instant::now(),
        });
        live.started_at = Some(start);
        assert_eq!(
            elapsed_text(&live),
            "01:35",
            "idle does not reset the clock"
        );
        assert_eq!(duration_text(3725), "1:02:05");
    }

    #[test]
    fn narrow_summary_values_end_on_a_whole_word() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let l = clip_words(
            vec![
                Span::raw(" Files        "),
                Span::raw("not tracked for shell"),
            ],
            30,
        );
        assert_eq!(text(&l), " Files        not tracked for…");
        let l = clip_words(vec![Span::raw("opencode/big-pickle")], 10);
        assert_eq!(text(&l), "opencode/…");
    }

    #[test]
    fn ended_tasks_show_a_frozen_duration_or_a_dash() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(fin(Some(129)));
        t.stopped_by_user = true;
        let start = Utc::now() - chrono::Duration::seconds(300);
        t.started_at = Some(start);
        t.finished_at = Some(start + chrono::Duration::seconds(41));
        let texts: Vec<String> = summary_lines(&t, true, ON).iter().map(text).collect();
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Duration") && l.contains("00:41")),
            "{texts:?}"
        );
        let (left, _) = pane_foot(&t, std::path::Path::new("/tmp/p"), None, 70, ON);
        assert!(
            text(&left).contains("00:41") && !text(&left).contains("stopped by you"),
            "{}",
            text(&left)
        );
        // No end recorded (an orphan read from its file): a dash.
        let mut o = task(fin(None));
        o.orphaned = true;
        o.started_at = Some(start);
        assert_eq!(elapsed_text(&o), "–");
    }

    #[test]
    fn another_windows_card_drops_the_model_before_its_tag() {
        let mut t = task(TaskState::Elsewhere);
        t.last_write = Some(std::time::SystemTime::now());
        t.model = "opencode/big-pickle".into();
        t.engine = EngineId::OpenCode;
        let lines = rail_lines(&t, false, 40, false, ON);
        let line2 = text(&lines[1]);
        assert!(!line2.contains("elsewhere"), "{line2}");
        let wide = text(&rail_lines(&t, false, 60, false, ON)[1]);
        assert!(
            wide.contains("OpenCode · active · opencode/big-pickle · other window"),
            "{wide}"
        );
        let narrow = text(&rail_lines(&t, false, 32, false, ON)[1]);
        assert!(narrow.contains("OpenCode · other window"), "{narrow}");
        let tag = lines[1]
            .spans
            .iter()
            .find(|s| s.content == "other window")
            .unwrap();
        assert_eq!(tag.style, ON.muted(), "the tag is muted");
        for l in &lines {
            assert!(l.width() <= 40, "{}", text(l));
        }
        let tab = text(&stage_tab(Some(&t), true, None, 80, ON));
        assert!(tab.contains("other window"), "{tab}");
    }

    #[test]
    fn a_call_cut_off_by_the_end_reads_not_finished() {
        let mut t = crate::test_support::governed_task(true);
        t.state = fin(None);
        let texts: Vec<String> = governance_lines(&t, true, 110, false, ON)
            .iter()
            .map(text)
            .collect();
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Read") && l.contains("not finished")),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|l| l.contains("running")), "{texts:?}");
        let rows = watch_rows(&t);
        assert!(rows.iter().any(|r| r.outcome == "not finished"));
        assert!(!rows.iter().any(|r| r.outcome == "running"));
    }

    #[test]
    fn a_call_without_a_verdict_never_shows_allow() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t = crate::test_support::governed_task(true);
        let texts: Vec<String> = governance_lines(&t, true, 110, false, ON)
            .iter()
            .map(text)
            .collect();
        // The fixture's Bash call has no verdict: `no rule`, not ALLOW.
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Bash") && l.contains("no rule"))
                || !texts.iter().any(|l| l.contains("Bash")),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|l| l.contains("Allow")), "{texts:?}");
        assert_eq!(t.allow, 0, "the rail ✓ counts verdict allows only");
        let row = tool_call_row("Bash", "none", "ls", false, ON);
        assert!(row.iter().any(|s| s.content == "no rule"));
        let row = tool_call_row("Bash", "none", "ls", true, ON);
        assert!(row.iter().any(|s| s.content == "recorded"));
        assert!(!row.iter().any(|s| s.content.contains("would allow")));
    }

    #[test]
    fn the_welcome_stage_has_an_empty_inspector() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut t = task(TaskState::Elsewhere);
        t.last_write = Some(std::time::SystemTime::now());
        t.model = "elsewhere-model-xyz".into();
        app.tasks.push(t);
        // The home screen: no tile shows an agent (another window's runs).
        app.tiles = vec![None];
        app.selected = None;
        app.open_form();
        let mut term = Terminal::new(TestBackend::new(160, 50)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer().clone();
        let screen: String = (0..50)
            .map(|y| {
                (0..160)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(screen.contains("nothing to inspect yet"), "{screen}");
        let inspector: String = screen.lines().skip(40).collect::<Vec<_>>().join("\n");
        assert!(!inspector.contains("elsewhere-model-xyz"), "{inspector}");
    }

    /// The whole frame at `w` x `h`, cell by cell.
    fn frame(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        term.backend().buffer().clone()
    }

    #[test]
    fn the_visual_refresh_tokens_and_rules_hold_on_every_drawn_cell() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let rgb = |t: theme::Tone| Color::Rgb(t.rgb.0, t.rgb.1, t.rgb.2);
        // The table's values.
        assert_eq!(theme::BG_CARD.rgb, (0x0f, 0x12, 0x16));
        assert_eq!(theme::BG_SELECTED.rgb, (0x16, 0x1a, 0x1f));
        assert_eq!(theme::BORDER.rgb, (0x1f, 0x24, 0x2b));
        // The focused border is the text tone; the accent is the
        // header's `◆` alone.
        assert_eq!(theme::BORDER_FOCUS, theme::TEXT);
        assert_eq!(theme::TEXT.rgb, (0xe8, 0xee, 0xf5));
        assert_eq!(theme::TEXT_SECONDARY.rgb, (0xb4, 0xc0, 0xcc));
        assert_eq!(theme::TEXT_MUTED.rgb, (0x7a, 0x87, 0x97));
        assert_eq!(theme::ACCENT.rgb, (0xbc, 0xd4, 0xf0));
        let never = [
            theme::SPEND,
            theme::ACCENT_SECONDARY,
            theme::ENGINE_CLAUDE,
            theme::ENGINE_CODEX,
            theme::ENGINE_GEMINI,
            theme::ENGINE_OPENCODE,
        ]
        .map(rgb);
        for (w, h) in [(120u16, 42u16), (140, 42), (180, 45)] {
            let (mut app, a, _) = two_pane_app();
            app.palette = ON;
            app.typing = false;
            let buf = frame(&mut app, w, h);
            let cells = || (0..h).flat_map(|y| (0..w).map(move |x| (x, y)));
            for (x, y) in cells() {
                let c = &buf[(x, y)];
                // No dim attribute, never italic; SPEND, ENGINE_* and
                // ACCENT_SECONDARY are never drawn.
                assert!(!c.modifier.contains(Modifier::DIM), "dim at {x},{y}");
                assert!(!c.modifier.contains(Modifier::ITALIC), "italic at {x},{y}");
                assert!(!never.contains(&c.fg) && !never.contains(&c.bg), "{x},{y}");
            }
            // The terminal's background is never painted in the chrome:
            // the header row has no fill while nobody waits.
            assert!((0..w).all(|x| buf[(x, 0)].bg == Color::Reset), "{w}x{h}");
            // Tile corners: the focused one the text tone, the other BORDER.
            let corners: Vec<Color> = cells()
                .filter(|&(x, y)| buf[(x, y)].symbol() == "╭")
                .map(|(x, y)| buf[(x, y)].fg)
                .collect();
            assert_eq!(
                corners.iter().filter(|c| **c == rgb(theme::TEXT)).count(),
                1,
                "{w}x{h}: {corners:?}"
            );
            // The accent is drawn once on the screen: the header's `◆`.
            let accents: Vec<(u16, u16)> = cells()
                .filter(|&(x, y)| buf[(x, y)].fg == rgb(theme::ACCENT))
                .filter(|&(x, y)| buf[(x, y)].symbol().trim() != "")
                .collect();
            assert!(
                accents.iter().all(|&(x, y)| buf[(x, y)].symbol() == "◆"),
                "{w}x{h}: {accents:?}"
            );
            assert!(corners.contains(&rgb(theme::BORDER)), "{corners:?}");
            // The selected rail row: the band and one `▸` in the accent.
            // Where the rail folds into the strip, the chip's band alone.
            let marks: Vec<(u16, u16)> = cells()
                .filter(|&(x, y)| buf[(x, y)].symbol() == SELECTED_MARKER)
                .collect();
            if marks.is_empty() {
                assert!(
                    cells().any(|(x, y)| buf[(x, y)].bg == rgb(theme::BG_SELECTED)),
                    "{w}x{h}: the strip's band"
                );
                continue;
            }
            assert_eq!(marks.len(), 1, "{w}x{h}: one marker");
            let (mx, my) = marks[0];
            assert_eq!(buf[(mx, my)].fg, rgb(theme::TEXT));
            assert_eq!(buf[(mx + 2, my)].bg, rgb(theme::BG_SELECTED));
            let row: String = (0..w).map(|x| buf[(x, my)].symbol()).collect();
            let name = app.tasks.iter().find(|t| t.id == a).unwrap().name.clone();
            assert!(row.contains(&name), "{row}");
            // Bold only for headings, key names, the selected row's first
            // span and the product name: never on a muted word.
            for (x, y) in cells() {
                let c = &buf[(x, y)];
                if c.modifier.contains(Modifier::BOLD) {
                    assert_ne!(c.fg, rgb(theme::TEXT_MUTED), "bold muted at {x},{y}");
                }
            }
        }
        // 16 colours: the border and selection greys never map to black.
        let (mut app, _, _) = two_pane_app();
        app.palette = Palette::new(Depth::Ansi16);
        app.typing = false;
        let buf = frame(&mut app, 140, 42);
        let cells = || (0..42u16).flat_map(|y| (0..140u16).map(move |x| (x, y)));
        let corners: Vec<Color> = cells()
            .filter(|&(x, y)| buf[(x, y)].symbol() == "╭")
            .map(|(x, y)| buf[(x, y)].fg)
            .collect();
        assert!(
            !corners.is_empty() && !corners.contains(&Color::Indexed(0)),
            "{corners:?}"
        );
        assert!(corners.contains(&Color::Indexed(8)), "{corners:?}");
        let (mx, my) = cells()
            .find(|&(x, y)| buf[(x, y)].symbol() == SELECTED_MARKER)
            .expect("the marker");
        assert_eq!(buf[(mx + 2, my)].bg, Color::Indexed(8));
        // No text is drawn in its own background's colour.
        for (x, y) in cells() {
            let c = &buf[(x, y)];
            if c.symbol() != " " && c.bg != Color::Reset {
                assert_ne!(c.fg, c.bg, "{x},{y} {:?}", c.symbol());
            }
        }
        // NO_COLOR: no dim, and the focused tile's border is bold.
        let (mut app, _, _) = two_pane_app();
        app.palette = OFF;
        app.typing = false;
        let buf = frame(&mut app, 140, 42);
        assert!(cells().all(|(x, y)| !buf[(x, y)].modifier.contains(Modifier::DIM)));
        let bold: Vec<bool> = cells()
            .filter(|&(x, y)| buf[(x, y)].symbol() == "╭")
            .map(|(x, y)| buf[(x, y)].modifier.contains(Modifier::BOLD))
            .collect();
        assert_eq!(bold.iter().filter(|b| **b).count(), 1, "{bold:?}");
        assert!(bold.len() > 1, "{bold:?}");
        // The home's brand is two block rows and a byline, and the stage fits its content:
        // no blank band between the form and RECENT.
        assert_eq!(govrun_tui::WORDMARK_ROWS_PLAIN, 1);
        for w in [120u16, 140] {
            let mut app = App::new(crate::test_support::context(), (20, 60));
            app.palette = ON;
            let mut t = task(fin(Some(0)));
            t.started_at = Some(Utc::now());
            app.tasks.push(t);
            app.tiles = vec![None];
            app.open_form();
            let buf = frame(&mut app, w, 42);
            let rows: Vec<String> = (0..42u16)
                .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
                .collect();
            let hints = rows
                .iter()
                .position(|r| r.trim_end().ends_with("←/→ engine  Esc close"))
                .expect("form hints");
            let recent = rows
                .iter()
                .position(|r| r.contains("Recent"))
                .expect("Recent");
            assert!(recent > hints && recent - hints <= 2, "{}", rows.join("\n"));
            // The block wordmark's two rows, then the byline.
            let mark = rows
                .iter()
                .position(|r| r.contains(govrun_tui::BLOCK_ROWS[0]))
                .expect("wordmark");
            assert!(rows[mark + 1].contains(govrun_tui::BLOCK_ROWS[1]), "{w}");
            assert!(rows[mark + 2].contains(govrun_tui::BYLINE), "{w}");
        }
    }

    #[test]
    fn at_sixteen_colours_an_engines_hidden_text_stays_hidden() {
        let (mut app, a, _) = two_pane_app();
        app.palette = Palette::new(Depth::Ansi16);
        app.typing = false;
        // The engine writes `secret` bright black on bright black.
        let screen = app
            .tasks
            .iter()
            .find(|t| t.id == a)
            .unwrap()
            .screen
            .clone()
            .unwrap();
        screen
            .lock()
            .unwrap()
            .process(b"\x1b[1;1H\x1b[90;100msecret\x1b[0m");
        let buf = frame(&mut app, 140, 42);
        let (x, y) = (0..42u16)
            .flat_map(|y| (0..140u16).map(move |x| (x, y)))
            .find(|&(x, y)| {
                buf[(x, y)].symbol() == "s"
                    && buf[(x + 1, y)].symbol() == "e"
                    && buf[(x + 5, y)].symbol() == "t"
            })
            .expect("the engine's text");
        let c = &buf[(x, y)];
        assert_eq!((c.fg, c.bg), (Color::Indexed(8), Color::Indexed(8)));
    }

    #[test]
    fn the_bare_launcher_keeps_the_legend_in_help_and_four_hints_in_the_footer() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(140u16, 42u16), (180, 45)] {
            let (mut app, _, _) = two_pane_app();
            app.palette = ON;
            app.typing = false;
            let rows = screen_rows(&mut app, w, h);
            let all = rows.join("\n");
            // The rail: no legend rows; its heading carries the counts.
            for word in ["◐ idle", "○ orphaned", "⚑ flags"] {
                assert!(!all.contains(word), "{word} at {w}x{h}:\n{all}");
            }
            assert!(all.contains("2 running · 0 done"), "{all}");
            assert!(!all.contains("Agents ("), "{all}");
            // The footer: at most four `key word` hints.
            let (_, chips) = footer_parts(&app, usize::from(w));
            assert!((3..=4).contains(&chips.len()), "{chips:?}");
            // The header: name and version, then the collapsed
            // governance strip at the right edge.
            assert!(
                rows[0].trim_end() == " ◆ GovRun Launcher 0.1.0"
                    || (rows[0].starts_with(" ◆ GovRun Launcher 0.1.0")
                        && rows[0].contains("governance ·")),
                "{w}x{h}: {}",
                rows[0]
            );
        }
        // `?` has the legend now.
        let help: String = help_lines(64, false, ON)
            .iter()
            .map(text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            help.contains("◐ idle") && help.contains("⚑ flags"),
            "{help}"
        );
    }

    #[test]
    fn a_call_in_flight_rolls_the_dots_in_the_column_and_on_the_rail() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        let wait = |tick| Wait {
            tick,
            style: govrun_tui::WaitStyle {
                color: true,
                ascii: false,
                still: false,
            },
            now: Utc::now(),
        };
        let col = |t: &ViewTask, tick| -> Vec<String> {
            column_lines_at(Some(t), true, 60, true, wait(tick), ON)
                .iter()
                .map(text)
                .collect()
        };
        // A model call in flight: no dots row under the calls (the state
        // row beside the visor carries them), and the rail entry's dots
        // before the name.
        let mut t = with_events(
            task(run),
            vec![EventKind::ModelCallStarted {
                tokens_estimate: 900,
            }],
        );
        t.name = "fix login".into();
        assert_eq!(in_flight(&t).map(|f| f.0).as_deref(), Some("thinking"));
        for tick in [0, 3] {
            let rows = col(&t, tick);
            assert!(!rows.iter().any(|r| r.contains("thinking")), "{rows:?}");
        }
        let card = card_lines_at(&t, false, false, 40, false, wait(6), ON);
        assert!(
            text(&card[0]).starts_with("  ·◦● fix login"),
            "{}",
            text(&card[0])
        );
        // A tool call running: its own row is the indicator.
        let t = with_events(
            t,
            vec![
                EventKind::ModelCall {
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    provider: "anthropic".into(),
                    route: None,
                    model: "claude".into(),
                    input_tokens: 1,
                    output_tokens: 1,
                    cost_usd: 0.0,
                    latency_ms: 1,
                    context_files: vec![],
                },
                EventKind::ToolCallStarted {
                    tool: "bash".into(),
                    summary: "bash · ls".into(),
                    subject: "bash · ls".into(),
                },
            ],
        );
        // The column's row is still, `◦ … · running`, with no
        // dots of its own.
        let rows = col(&t, 0);
        assert!(
            rows.iter().any(|r| r.starts_with(" ◦ bash · ls · running")),
            "{rows:?}"
        );
        assert!(!rows.iter().any(|r| r.contains("●◦·")), "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("thinking")), "{rows:?}");
        // Settled: the plain row and glyph again, and no dots anywhere.
        let t = with_events(
            t,
            vec![EventKind::ToolCall {
                tool: "bash".into(),
                command: Some("ls".into()),
                paths: vec![],
                exit_code: Some(0),
                bytes_returned: 0,
                error: None,
            }],
        );
        assert_eq!(in_flight(&t), None);
        let card = card_lines_at(&t, false, false, 40, false, wait(6), ON);
        assert!(!text(&card[0]).contains('◦'), "{}", text(&card[0]));
    }

    #[test]
    fn the_waiting_clock_repaints_only_while_a_call_is_in_flight() {
        let ms = std::time::Duration::from_millis;
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.mascot_animate = true;
        app.tasks.push(task(TaskState::Running {
            since: std::time::Instant::now(),
        }));
        // Idle: no repaint however much time passes.
        for t in [0u64, 250, 1_000, 5_000] {
            assert!(!app.advance_wait_tick(ms(t)));
        }
        // In flight: one repaint per frame (three ticks), none within one,
        // none within the same tick.
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.events
            .push(ev(EventKind::ModelCallStarted { tokens_estimate: 1 }));
        app.tasks.push(t);
        assert!(app.advance_wait_tick(ms(5_250)), "frame changed");
        assert!(!app.advance_wait_tick(ms(5_260)), "same tick");
        assert!(!app.advance_wait_tick(ms(5_340)), "same frame");
        assert!(app.advance_wait_tick(ms(5_500)), "next frame");
        // Still (`GOVRUN_MASCOT=still`): the dots stand, the time still
        // moves: one repaint per whole second.
        app.mascot_animate = false;
        assert!(!app.advance_wait_tick(ms(5_750)), "same second");
        assert!(app.advance_wait_tick(ms(6_000)), "a new second");
        assert!(!app.advance_wait_tick(ms(6_500)));
    }

    #[test]
    fn launcher_face_repaints_only_at_blink_boundaries() {
        let ms = std::time::Duration::from_millis;
        let mut app = App::new(crate::test_support::context(), (40, 120));
        app.open_form();
        app.mascot_animate = true;
        app.reduced_motion = false;
        // No startup sweep: still until the blink at tick 71 (5.95 s).
        assert!(!app.advance_wait_tick(ms(100)), "no startup flap");
        assert!(!app.advance_wait_tick(ms(4_000)), "no glance");
        assert!(app.advance_wait_tick(ms(5_950)), "blink starts");
        assert!(app.advance_wait_tick(ms(6_000)), "blink ends");
        assert!(!app.advance_wait_tick(ms(6_250)), "same frame");
        app.mascot_animate = false;
        assert!(!app.advance_wait_tick(ms(11_950)), "still mode");
        app.mascot_animate = true;
        app.reduced_motion = true;
        assert!(!app.advance_wait_tick(ms(17_950)), "reduced motion");
        let blink = govrun_mascot::BLINK_EVERY - 1;
        assert_eq!(launcher_face_frame(blink, false), 0);
        assert!((0..blink).all(|t| launcher_face_frame(t, true) == 0));
        assert_eq!(launcher_face_frame(blink, true), 1);
        assert_eq!(launcher_face_frame(blink + 1, true), 0);
    }

    #[test]
    fn in_flight_ends_on_every_settling_event_and_parallel_calls_stay_apart() {
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        let started = |tool: &str, sub: &str| EventKind::ToolCallStarted {
            tool: tool.into(),
            summary: String::new(),
            subject: sub.into(),
        };
        let done = |tool: &str| EventKind::ToolCall {
            tool: tool.into(),
            command: None,
            paths: vec![],
            exit_code: Some(0),
            bytes_returned: 0,
            error: None,
        };
        let word = |kinds: Vec<EventKind>| in_flight(&with_events(task(run), kinds)).map(|f| f.0);
        let think = EventKind::ModelCallStarted { tokens_estimate: 1 };
        assert_eq!(word(vec![think.clone()]).as_deref(), Some("thinking"));
        // Every settling event ends it.
        for end in [
            EventKind::Interrupted {
                turn: 1,
                tokens_sent_estimate: 1,
            },
            EventKind::TaskFinished {
                cost_usd: 0.0,
                files_changed: 0,
                flags: 0,
                exit_code: Some(0),
                reason: None,
                error: None,
            },
            EventKind::TaskStarted {
                engine: EngineId::Native,
                model: "m".into(),
                cwd: "/w".into(),
                pid: None,
                enforced: None,
                rules: None,
                name: None,
                session: None,
                continues: None,
            },
        ] {
            assert_eq!(word(vec![think.clone(), end.clone()]), None, "{end:?}");
            assert_eq!(
                word(vec![started("bash", "ls"), end.clone()]),
                None,
                "{end:?}"
            );
        }
        // An ask (its row) is waiting, not in flight; a deny closes the
        // call; an allow runs it again.
        let ask = EventKind::Verdict {
            tool: "bash".into(),
            verdict: VerdictKind::Ask,
            rule: None,
            reason: None,
        };
        // The gate's `ask` verdict alone does not park; its `ask` row does.
        assert_eq!(
            word(vec![started("bash", "ls"), ask.clone()]).as_deref(),
            Some("bash · ls")
        );
        assert_eq!(
            word(vec![
                started("bash", "ls"),
                EventKind::Ask {
                    tool: "bash".into(),
                    ask_id: "a".into(),
                    justification: String::new(),
                }
            ]),
            None
        );
        let deny = EventKind::Verdict {
            tool: "bash".into(),
            verdict: VerdictKind::Deny,
            rule: Some("user".into()),
            reason: None,
        };
        assert_eq!(word(vec![started("bash", "ls"), deny]), None);
        // The gate's sequence for one of two parallel shell calls: the
        // verdict and the row park one call only; the answer's own verdict
        // closes nothing else.
        let ask_row = EventKind::Ask {
            tool: "bash".into(),
            ask_id: "a".into(),
            justification: String::new(),
        };
        let answer = |a: &str| EventKind::AskResolved {
            ask_id: "a".into(),
            answer: a.into(),
            via: None,
        };
        let parked = with_events(
            task(run),
            vec![
                started("bash", "ls"),
                started("bash", "pwd"),
                ask.clone(),
                ask_row.clone(),
            ],
        );
        let (_, running) = flights(&parked);
        assert_eq!(running.len(), 1, "one parked, one runs");
        // The second call asked: the first still runs.
        assert_eq!(running[0].subject, "ls", "{running:?}");
        let allowed = with_events(
            task(run),
            vec![
                started("bash", "ls"),
                started("bash", "pwd"),
                ask.clone(),
                ask_row.clone(),
                answer("allow"),
                EventKind::Verdict {
                    tool: "bash".into(),
                    verdict: VerdictKind::Allow,
                    rule: Some("user".into()),
                    reason: None,
                },
            ],
        );
        assert_eq!(flights(&allowed).1.len(), 2, "both run");
        let denied = with_events(
            task(run),
            vec![
                started("bash", "ls"),
                started("bash", "pwd"),
                ask,
                ask_row,
                answer("deny"),
                EventKind::Verdict {
                    tool: "bash".into(),
                    verdict: VerdictKind::Deny,
                    rule: Some("user".into()),
                    reason: None,
                },
            ],
        );
        let (_, running) = flights(&denied);
        assert_eq!(running.len(), 1, "the sibling still runs: {running:?}");
        assert_eq!(running[0].subject, "ls", "the one that asked was denied");
        // Parallel: two reads started, one finished: one still runs.
        let two = with_events(
            task(run),
            vec![
                started("read", "a.rs"),
                started("read", "b.rs"),
                done("read"),
            ],
        );
        let (_, running) = flights(&two);
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].subject, "b.rs");
        // Not live: nothing in flight.
        let mut ended = with_events(task(run), vec![started("bash", "ls")]);
        ended.state = fin(Some(0));
        assert_eq!(in_flight(&ended), None);
    }

    #[test]
    fn flights_are_read_once_per_change_of_the_audit() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.events
            .push(ev(EventKind::ModelCallStarted { tokens_estimate: 1 }));
        assert!(flights(&t).0.is_some());
        // The cached answer stands while the audit does not change.
        let key = crate::owned::lock(&t.flights_cache).as_ref().map(|c| c.0);
        assert_eq!(key, Some((1, t.events.last().map(|e| e.id), true)));
        assert!(flights(&t).0.is_some());
        // A new event, or the task ending, reads it again.
        t.events.push(ev(EventKind::ModelCall {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            provider: "anthropic".into(),
            route: None,
            model: "claude".into(),
            input_tokens: 1,
            output_tokens: 1,
            cost_usd: 0.0,
            latency_ms: 1,
            context_files: vec![],
        }));
        assert!(flights(&t).0.is_none());
        t.events
            .push(ev(EventKind::ModelCallStarted { tokens_estimate: 1 }));
        assert!(flights(&t).0.is_some());
        t.state = fin(Some(0));
        assert!(flights(&t).0.is_none());
    }

    #[test]
    fn the_recent_table_has_a_header_over_its_columns() {
        let h = text(&recent_header(100, ON));
        for col in ["Engine", "Model", "State", "Duration", "Started"] {
            assert!(h.contains(col), "{h}");
        }
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut t = task(fin(Some(0)));
        t.started_at = Some(Utc::now());
        app.tasks.push(t);
        let lines = recent_lines(&app, 100, 10, ON);
        assert!(text(&lines[0]).contains("Recent"));
        assert!(text(&lines[1]).contains("Engine"));
        let row = text(&lines[2]);
        let col = |s: &str, w: &str| s[..s.find(w).unwrap()].width();
        assert_eq!(col(&row, "Claude Code"), col(&h, "Engine"), "{row}\n{h}");
        assert_eq!(col(&row, "completed"), col(&h, "State"), "{row}\n{h}");
    }

    #[test]
    fn no_destination_rows_say_none_recorded() {
        let mut t = task(fin(Some(0)));
        t.engine = EngineId::Native;
        let col: Vec<String> = column_lines(Some(&t), true, 36, ON)
            .iter()
            .map(text)
            .collect();
        let at = col
            .iter()
            .position(|l| l.contains("Egress"))
            .expect("egress");
        assert_eq!(col[at + 1], " none recorded", "{col:?}");
        let gov: Vec<String> = governance_lines(&t, true, 100, false, ON)
            .iter()
            .map(text)
            .collect();
        assert!(
            gov.iter()
                .any(|l| l.contains("Egress") && l.contains("none recorded")),
            "{gov:?}"
        );
        assert!(
            !gov.iter()
                .any(|l| l.contains("Egress") && l.contains("not tracked"))
        );
    }

    #[test]
    fn untracked_sources_say_not_tracked_not_zero() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let t = task(fin(Some(0)));
        let texts: Vec<String> = governance_lines(&t, true, 100, false, ON)
            .iter()
            .map(text)
            .collect();
        assert!(
            texts
                .iter()
                .any(|l| l.contains("Egress") && l.contains(EGRESS_NONE)),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|l| l.contains("Egress (0)")), "{texts:?}");
        let card = rail_lines(&t, false, 32, false, ON);
        assert!(
            !card.iter().any(|l| text(l).contains('⚑')),
            "{}",
            text(&card[card.len() - 1])
        );
    }

    #[test]
    fn app_errors_read_unchecked_and_empty_rules_say_0_rules() {
        let row = tool_call_row("Bash", "unchecked", "timeout", false, ON);
        assert!(
            row.iter()
                .any(|s| s.content.contains("unchecked (app error)"))
        );
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.enforced = Some(true);
        t.app_rules = Some(0);
        t.events.push(ev(EventKind::VerdictUnavailable {
            tool: "Bash".into(),
            reason: "timeout".into(),
        }));
        let texts: Vec<String> = governance_lines(&t, true, 110, false, ON)
            .iter()
            .map(text)
            .collect();
        // The app error says more than the rule count: it wins the chip.
        assert!(
            texts[0].contains("enforced · unchecked (app error)"),
            "{}",
            texts[0]
        );
        assert!(
            texts.iter().any(|l| l.contains("unchecked (app error)")),
            "{texts:?}"
        );
        let w = watch_row(&t.events[0]).unwrap();
        assert!(w.outcome.starts_with("unchecked (app error)"));
        // Both carry through to the finished card's GOVERNANCE row.
        t.state = fin(Some(0));
        let card: Vec<String> = summary_lines(&t, false, ON).iter().map(text).collect();
        assert!(
            card.iter()
                .any(|l| l.contains("Governance") && l.contains("enforced · unchecked (app error)")),
            "{card:?}"
        );
        t.events.clear();
        let head = text(&governance_lines(&t, true, 110, false, ON)[0]);
        assert!(head.contains("enforced · 0 rules"), "{head}");
        let card: Vec<String> = summary_lines(&t, false, ON).iter().map(text).collect();
        assert!(
            card.iter()
                .any(|l| l.contains("Governance") && l.contains("enforced · 0 rules")),
            "{card:?}"
        );
    }

    #[test]
    fn a_card_moving_between_sections_leaves_no_stale_rail_row() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let screen = |term: &Terminal<TestBackend>| {
            let buf = term.backend().buffer().clone();
            (0..40u16)
                .map(|y| {
                    (0..32u16)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut a = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        a.seq = 1;
        let mut b = task(TaskState::Elsewhere);
        b.last_write = Some(std::time::SystemTime::now());
        b.engine = EngineId::OpenCode;
        let (ida, idb) = (a.id, b.id);
        app.tasks.push(a);
        app.tasks.push(b);
        app.history_open = Some(true);
        let before = app.rail_signature();
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        // The running agent ends: its card moves from AGENTS to DONE.
        app.tasks.iter_mut().find(|t| t.id == ida).unwrap().state = fin(Some(0));
        assert_ne!(app.rail_signature(), before, "a move changes the shape");
        term.draw(|f| draw(f, &mut app)).unwrap();
        let moved = screen(&term);
        let mut fresh = Terminal::new(TestBackend::new(120, 40)).unwrap();
        fresh.draw(|f| draw(f, &mut app)).unwrap();
        assert_eq!(moved, screen(&fresh), "the diffed frame equals a fresh one");
        // A card with nothing counted has no counter row, not `0 recorded`.
        let counters = moved.iter().filter(|r| r.contains("0 recorded")).count();
        assert_eq!(counters, 0, "{moved:#?}");
        let _ = idb;
    }

    fn with_events(mut t: ViewTask, kinds: Vec<EventKind>) -> ViewTask {
        for k in kinds {
            let mut e = ev(k);
            e.task_id = t.id;
            t.apply(e);
        }
        t
    }

    fn bash_started() -> EventKind {
        EventKind::ToolCallStarted {
            tool: "Bash".into(),
            summary: "ls".into(),
            subject: String::new(),
        }
    }

    fn bash_done() -> EventKind {
        EventKind::ToolCall {
            tool: "Bash".into(),
            command: Some("ls".into()),
            paths: vec![],
            exit_code: None,
            bytes_returned: 0,
            error: None,
        }
    }

    fn verdict_on(tool: &str, v: VerdictKind) -> EventKind {
        EventKind::Verdict {
            tool: tool.into(),
            verdict: v,
            rule: Some("rule".into()),
            reason: None,
        }
    }

    #[test]
    fn cards_count_every_call_in_the_task_word() {
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        // Observed, one recorded call and no verdict: never all zeros.
        let t = with_events(task(run), vec![bash_started(), bash_done()]);
        let lines = rail_lines(&t, false, 32, false, ON);
        assert_eq!(
            text(&lines[2]).trim(),
            "1 recorded",
            "no flag glyph while none is known"
        );
        // Enforced, calls no rule decided: the count, no glyphs.
        let mut e = task(run);
        e.enforced = Some(true);
        let e = with_events(e, vec![bash_started(), bash_done(), bash_started()]);
        let lines = rail_lines(&e, false, 32, false, ON);
        // The second call still runs: not checked until it settles. The
        // mode shows because it is enforced.
        assert_eq!(text(&lines[2]).trim(), "1 checked");
        // Enforced with verdicts: the glyphs that are not zero.
        let mut v = task(run);
        v.enforced = Some(true);
        let v = with_events(
            v,
            vec![
                bash_started(),
                verdict_on("Bash", VerdictKind::Allow),
                bash_done(),
                bash_started(),
                verdict_on("Bash", VerdictKind::Allow),
                bash_done(),
                bash_started(),
                verdict_on("Bash", VerdictKind::Deny),
            ],
        );
        let lines = rail_lines(&v, false, 40, false, ON);
        // A block shows on the card, so a background agent's is seen.
        assert_eq!(text(&lines[2]).trim(), "3 checked · 1 blocked");
        let mut flagged = with_events(
            task(run),
            vec![
                bash_started(),
                verdict_on("Bash", VerdictKind::Allow),
                bash_done(),
                bash_started(),
                verdict_on("Bash", VerdictKind::Allow),
                bash_done(),
                bash_started(),
                verdict_on("Bash", VerdictKind::Deny),
            ],
        );
        flagged.enforced = Some(false);
        flagged.flags.push(crate::model::Flag {
            severity: govrun_core::Severity::High,
            rule: "r".into(),
            what: "w".into(),
        });
        let lines = rail_lines(&flagged, false, 48, false, ON);
        assert_eq!(
            text(&lines[2]).trim(),
            "3 recorded · 1 would block · 1 flagged"
        );
        // Narrow: the parts go from the end; the count stays.
        let lines = rail_lines(&flagged, false, 20, false, ON);
        assert_eq!(text(&lines[2]).trim(), "3 recorded");
        // The finished card says the one counter phrase.
        let mut done = v;
        done.state = fin(Some(0));
        let card: Vec<String> = summary_lines(&done, false, ON).iter().map(text).collect();
        assert!(
            card.iter()
                .any(|l| l.contains("Tools") && l.trim_end().ends_with("3 checked · 1 blocked")),
            "{card:?}"
        );
        let mut one = t;
        one.state = fin(Some(0));
        let card: Vec<String> = summary_lines(&one, false, ON).iter().map(text).collect();
        assert!(
            card.iter()
                .any(|l| l.contains("Tools") && l.trim_end().ends_with("1 recorded")),
            "{card:?}"
        );
    }

    #[test]
    fn observed_tasks_never_say_blocked() {
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        let t = with_events(task(run), vec![bash_started(), bash_done()]);
        let (_, right) = pane_foot(&t, std::path::Path::new("/tmp/p"), None, 80, ON);
        assert_eq!(text(&right), " watch only ");
        assert_eq!(counter_phrase(&t), "1 recorded");
        let mut d = task(run);
        d.enforced = Some(false);
        let d = with_events(
            d,
            vec![bash_started(), verdict_on("Bash", VerdictKind::Deny)],
        );
        let (_, right) = pane_foot(&d, std::path::Path::new("/tmp/p"), None, 80, ON);
        assert_eq!(text(&right), " watch only ");
        assert_eq!(counter_phrase(&d), "1 recorded · 1 would block");
        let mut done = d;
        done.state = fin(Some(0));
        let card: Vec<String> = summary_lines(&done, false, ON).iter().map(text).collect();
        assert!(card.iter().any(|l| l.contains("1 would block")), "{card:?}");
        assert!(!card.iter().any(|l| l.contains(" blocked")), "{card:?}");
    }

    #[test]
    fn a_split_foot_keeps_the_full_zone_word_when_it_fits() {
        // 120x40 split: each foot has 39 columns.
        let start = Utc::now() - chrono::Duration::seconds(5);
        let mut t = with_events(
            task(TaskState::Running {
                since: std::time::Instant::now(),
            }),
            vec![bash_started(), bash_done()],
        );
        t.started_at = Some(start);
        let (_, right) = pane_foot(&t, std::path::Path::new("/tmp/p"), None, 50, ON);
        assert_eq!(text(&right), " watch only ");
        // A narrower pane keeps the zone in full or drops it: never `obs`.
        let (left, right) = pane_foot(&t, std::path::Path::new("/tmp/p"), None, 39, ON);
        let r = text(&right);
        assert!(r == " watch only " || r.is_empty(), "{r}");
        assert!(text(&left).contains(" 00:0"), "{}", text(&left));
        // Narrower still: the time stays; never a count.
        let (left, right) = pane_foot(&t, std::path::Path::new("/tmp/p"), None, 30, ON);
        assert!(!text(&right).contains("recorded"), "{}", text(&right));
        assert!(text(&left).contains("00:0"), "{}", text(&left));
        assert!(left.width() + right.width() <= 30);
    }

    #[test]
    fn the_call_count_equals_the_rows() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        // A started-then-finished pair and one still running: two calls,
        // two rows.
        let t = with_events(task(run), vec![bash_started(), bash_done(), bash_started()]);
        let texts: Vec<String> = governance_lines(&t, false, 110, false, ON)
            .iter()
            .map(text)
            .collect();
        // The running call is a row, but not recorded until it finishes.
        assert!(texts[0].contains("1 recorded"), "{texts:?}");
        assert!(
            texts.iter().any(|l| l.contains("Tool Calls (2)")),
            "{texts:?}"
        );
        let rows = texts.iter().filter(|l| l.contains("● Bash")).count();
        assert_eq!(rows, 2, "{texts:?}");
        assert_eq!(
            texts.iter().filter(|l| l.contains("running")).count(),
            1,
            "{texts:?}"
        );
        // A denied call: one call, one BLOCK row, nothing left running.
        let mut d = task(run);
        d.enforced = Some(true);
        let d = with_events(
            d,
            vec![bash_started(), verdict_on("Bash", VerdictKind::Deny)],
        );
        let texts: Vec<String> = governance_lines(&d, true, 110, false, ON)
            .iter()
            .map(text)
            .collect();
        assert!(texts[0].contains("1 checked · 1 blocked"), "{texts:?}");
        assert_eq!(texts.iter().filter(|l| l.contains("● Bash")).count(), 1);
        assert!(texts.iter().any(|l| l.contains("Block")), "{texts:?}");
        assert!(!texts.iter().any(|l| l.contains("running")), "{texts:?}");
        assert_eq!(d.checked(), 1);
    }

    #[test]
    fn finished_tasks_say_none_recorded_or_checked() {
        let texts = |t: &ViewTask| -> Vec<String> {
            governance_lines(t, false, 110, false, ON)
                .iter()
                .map(text)
                .collect()
        };
        let live = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        assert!(texts(&live).iter().any(|l| l.contains(COLUMN_EMPTY_CALLS)));
        let done = task(fin(Some(0)));
        let d = texts(&done);
        assert!(
            d.iter()
                .any(|l| l.contains("Tool Calls (0)") && l.contains("no calls recorded")),
            "{d:?}"
        );
        let mut enf = task(fin(Some(0)));
        enf.enforced = Some(true);
        let e = texts(&enf);
        assert!(e.iter().any(|l| l.contains("no calls checked")), "{e:?}");
        assert!(!e.iter().any(|l| l.contains(COLUMN_EMPTY_CALLS)), "{e:?}");
    }

    fn screen_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect())
            .collect()
    }

    /// The first brand row of the launcher home: the block wordmark's top
    /// row where blocks draw, else the one-row title.
    fn brand_top(version: &str, p: Palette) -> String {
        if govrun_tui::wordmark_is_block(p.mascot_mode()) {
            govrun_tui::BLOCK_ROWS[0].to_string()
        } else {
            launcher_title(version, p)
        }
    }

    #[test]
    fn launcher_face_has_ascii_fallback_and_brand_colours() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        assert!(LAUNCHER_FACE_ASCII.iter().all(|row| row.is_ascii()));
        assert!(launcher_face_ascii(Palette::themed(
            theme::Depth::None,
            false
        )));
        let color = Palette::themed(theme::Depth::True, false);
        assert_eq!(
            launcher_title("0.1.0", color),
            if launcher_face_ascii(color) {
                "GovRun  0.1.0"
            } else {
                "GovRun · 0.1.0"
            }
        );
        assert_eq!(
            LAUNCHER_FACE.iter().map(|r| r.width()).collect::<Vec<_>>(),
            [13; 4]
        );
        for frame in 0..=1 {
            for row in 0..LAUNCHER_FACE.len() {
                let rendered = launcher_face_row(row, frame, color);
                assert_eq!(
                    rendered
                        .iter()
                        .map(|span| span.content.width())
                        .sum::<usize>(),
                    13
                );
            }
        }
        let text = |row, frame| {
            launcher_face_row(row, frame, color)
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        // Only the eye row moves: the blink.
        for row in [0, 1, 3] {
            assert_eq!(text(row, 1), text(row, 0));
        }
        assert_ne!(text(2, 1), text(2, 0));
        let ascii = launcher_face_ascii(color);
        assert_eq!(
            text(2, 0),
            if ascii {
                "  | o _ o |  "
            } else {
                "  █ ◉ _ ◉ █  "
            }
        );
        assert_eq!(
            text(2, 1),
            if ascii {
                "  | - _ - |  "
            } else {
                "  █ - _ - █  "
            }
        );
        assert_eq!(LAUNCHER_FACE_ASCII[0], "  o\\     /o  ");
        assert_eq!(LAUNCHER_FACE[0], "  •╲     ╱•  ");
        if !ascii {
            // A grey shell; the idle visor grey.
            let eyes = launcher_face_row(2, 0, color);
            let (r, g, b) = govrun_tui::theme::SECONDARY_ROLE.dark;
            assert_eq!(eyes[1].style.fg, Some(Color::Rgb(r, g, b)));
            assert_eq!(eyes[2].content, " ◉ _ ◉ ");
            let (r, g, b) = govrun_tui::theme::VISOR_REST_ROLE.dark;
            assert_eq!(eyes[2].style.bg, Some(Color::Rgb(r, g, b)));
        }
        assert_eq!(
            launcher_title("0.1.0", Palette::themed(theme::Depth::None, false)),
            "GovRun  0.1.0"
        );
        let title = launcher_title("0.1.0", Palette::themed(theme::Depth::True, false));
        let face_width = 1
            + LAUNCHER_FACE[0].width()
            + LAUNCHER_FACE_GAP
            + title.width().max(govrun_tui::HARNESS_BY.width());
        assert!(launcher_face_fits(
            face_width,
            &title,
            govrun_tui::MascotMode::Animate
        ));
        assert!(!launcher_face_fits(
            face_width - 1,
            &title,
            govrun_tui::MascotMode::Animate
        ));
        assert!(!launcher_face_fits(
            face_width,
            &title,
            govrun_tui::MascotMode::Off
        ));
        let rgb = |c: (u8, u8, u8)| Some(Color::Rgb(c.0, c.1, c.2));
        assert_eq!(
            launcher_face_style(Palette::themed(theme::Depth::True, false)).fg,
            rgb(govrun_tui::theme::SECONDARY_ROLE.dark)
        );
        assert_eq!(
            launcher_face_style(Palette::themed(theme::Depth::True, true)).fg,
            rgb(govrun_tui::theme::SECONDARY_ROLE.light)
        );
        assert!(matches!(
            launcher_face_style(Palette::themed(theme::Depth::Ansi256, false)).fg,
            Some(Color::Indexed(_))
        ));
        assert!(matches!(
            launcher_face_style(Palette::themed(theme::Depth::Ansi16, false)).fg,
            Some(Color::Indexed(i)) if i < 16
        ));
    }

    #[test]
    fn launcher_face_renders_in_the_shell_grey_and_plain_ascii() {
        let (r, g, b) = govrun_tui::theme::SECONDARY_ROLE.dark;
        for (depth, expected) in [
            (theme::Depth::True, Color::Rgb(r, g, b)),
            (theme::Depth::None, Color::Reset),
        ] {
            let mut app = App::new(crate::test_support::context(), (40, 120));
            app.palette = Palette::themed(depth, false);
            app.open_form();
            let buf = frame(&mut app, 120, 40);
            let title = brand_top(&app.version, app.palette);
            let block = govrun_tui::wordmark_is_block(app.palette.mascot_mode());
            let (x, y) = (0..40u16)
                .flat_map(|y| (0..120u16).map(move |x| (x, y)))
                .find(|&(x, y)| {
                    buf[(x, y)].symbol() == title.chars().next().unwrap().to_string()
                        && (x..120)
                            .map(|col| buf[(col, y)].symbol())
                            .collect::<String>()
                            .starts_with(&title)
                })
                .expect("launcher wordmark");
            // The block text starts on the face's first row; the one-row
            // title is centred on the face, so on its second.
            let y = if block { y } else { y - 1 };
            let face = &buf[(x - 12, y + 1)];
            assert_eq!(
                face.fg,
                if launcher_face_ascii(app.palette) {
                    Color::Reset
                } else {
                    expected
                }
            );
            if depth == theme::Depth::None {
                assert_eq!(face.symbol(), ".");
                assert_eq!(buf[(x - 11, y + 2)].symbol(), "o");
            } else {
                assert!(face.symbol() == "▄" || face.symbol() == ".");
                if face.symbol() == "▄" {
                    assert_eq!(buf[(x - 12, y + 2)].fg, Color::Rgb(0xea, 0xf8, 0xff));
                    assert_eq!(buf[(x - 12, y + 2)].bg, Color::Rgb(0x20, 0x23, 0x2b));
                }
            }
        }
    }

    #[test]
    fn narrow_launcher_wraps_tagline_before_form_and_recent() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new(crate::test_support::context(), (40, 120));
        app.tasks.push(task(fin(Some(0))));
        app.open_form();
        let width = 25usize;
        let (_, brand) = launcher_brand_layout(&app.version, width, app.palette);
        assert_eq!(brand.len(), 3, "{brand:?}");
        let height = welcome_stage_rows(&app, width);
        assert_eq!(height, 20);
        let mut term = Terminal::new(TestBackend::new(width as u16, 35)).unwrap();
        let mut bottom = 0;
        term.draw(|f| {
            let area = Rect::new(0, 0, width as u16, height);
            bottom = draw_form(f, &app, area, true, area, &mut HitMap::default()).unwrap();
            let recent = Rect::new(0, bottom + 1, width as u16, 35 - bottom - 1);
            f.render_widget(
                Paragraph::new(recent_lines(
                    &app,
                    width,
                    recent.height as usize,
                    app.palette,
                )),
                recent,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        let rows: Vec<String> = (0..35u16)
            .map(|y| (0..width as u16).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let tagline_end = rows.iter().position(|r| r.contains(&brand[2])).unwrap();
        let hints = rows
            .iter()
            .position(|r| r.contains("Enter launch"))
            .unwrap();
        let recent = rows.iter().position(|r| r.contains("Recent")).unwrap();
        assert!(tagline_end < hints && hints < recent, "{}", rows.join("\n"));
        assert_eq!(recent, usize::from(bottom + 1), "{}", rows.join("\n"));
        assert_eq!(bottom, height);

        let empty = App::new(crate::test_support::context(), (40, 120));
        assert_eq!(
            usize::from(welcome_stage_rows(&empty, width)),
            WelcomePlan {
                banner: true,
                gaps: true
            }
            .rows(
                launcher_brand_layout(&empty.version, width, empty.palette)
                    .1
                    .len(),
                first_run_lines(width - 1).len(),
            )
        );
    }

    #[test]
    fn thirty_column_launcher_keeps_full_securevector_descriptor() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new(crate::test_support::context(), (40, 120));
        app.open_form();
        let width = 30usize;
        let (face, _) = launcher_brand_layout(&app.version, width, app.palette);
        assert!(!face);
        let height = welcome_stage_rows(&app, width);
        let mut term = Terminal::new(TestBackend::new(width as u16, height)).unwrap();
        term.draw(|f| {
            let area = Rect::new(0, 0, width as u16, height);
            draw_form(f, &app, area, true, area, &mut HitMap::default());
        })
        .unwrap();
        let buf = term.backend().buffer();
        let rows: Vec<String> = (0..height)
            .map(|y| (0..width as u16).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        // The full byline does not fit beside nothing at 30 columns: the
        // short one keeps the whole company name.
        assert!(
            rows.iter().any(|r| r.contains("0.1.0 · by SecureVector")),
            "{rows:?}"
        );
        assert!(
            !rows.iter().any(|r| r.contains(LAUNCHER_FACE[1])),
            "{rows:?}"
        );
    }

    #[test]
    fn sixteen_colours_leave_only_system_colours_on_screen() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut app = App::new(crate::test_support::context(), (40, 120));
        app.palette = Palette::new(theme::Depth::Ansi16);
        app.open_form();
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        for c in buf.content() {
            for col in [c.fg, c.bg] {
                assert!(
                    !matches!(col, Color::Rgb(..)) && !matches!(col, Color::Indexed(i) if i > 15),
                    "{col:?}"
                );
            }
        }
    }

    #[test]
    fn the_launcher_face_moves_only_when_enabled() {
        let mut app = App::new(crate::test_support::context(), (40, 120));
        app.mascot_animate = true;
        app.open_form();
        let still = screen_rows(&mut app, 120, 40);
        // The blink tick.
        app.wait_tick = govrun_mascot::BLINK_EVERY - 1;
        assert_ne!(screen_rows(&mut app, 120, 40), still);
        app.mascot_animate = false;
        assert_eq!(screen_rows(&mut app, 120, 40), still);
        app.mascot_animate = true;
        app.reduced_motion = true;
        assert_eq!(screen_rows(&mut app, 120, 40), still);
        assert!(still.iter().any(|r| r.contains(govrun_tui::BYLINE)));
    }

    #[test]
    fn the_home_has_no_card_border_or_title_above_the_wordmark() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut app = App::new(crate::test_support::context(), (40, 120));
        app.open_form();
        let rows = screen_rows(&mut app, 120, 40);
        let all = rows.join("\n");
        assert!(rows[0].contains("◆ GovRun"), "{all}");
        assert!(!rows[0].contains(govrun_tui::LAUNCHER_PHRASE), "{all}");
        // Right of the rail, nothing but the wordmark block until the
        // form: no rule, no corner, no `new agent` title.
        let wm = rows
            .iter()
            .position(|r| r.contains(&brand_top(&app.version, app.palette)))
            .expect("wordmark");
        for r in &rows[1..wm] {
            let stage: String = r.chars().skip(36).collect();
            assert!(!stage.chars().any(|c| "─│╭╮╰╯┌┐└┘".contains(c)), "{all}");
        }
        assert!(!all.contains("new agent"), "{all}");
        // The form fields keep their own boxes.
        assert!(all.contains('┌') || all.contains('╭'), "{all}");
    }

    #[test]
    fn welcome_at_80x24_fits_the_form_and_an_ellipsized_empty_state() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        let rows = screen_rows(&mut app, 80, 24);
        let all = rows.join("\n");
        // First run: the first-run line and the whole form fit at this height.
        assert!(all.contains("its tool calls show"), "{all}");
        assert!(all.contains("Enter launch"), "the hint row shows: {all}");
        assert!(all.contains(" name "), "the name field shows: {all}");
        // The wordmark remains when there is no room for the seven-row face.
        let by = rows
            .iter()
            .find(|r| r.contains(govrun_tui::BYLINE))
            .expect("the wordmark's brand line");
        let col = by
            .find(govrun_tui::BYLINE)
            .map_or(0, |i| by[..i].chars().count());
        // No block art but the wordmark's own two rows reaches into the
        // text column.
        assert!(
            rows.iter()
                .filter(|r| !govrun_tui::BLOCK_ROWS.iter().any(|b| r.contains(b)))
                .all(|r| !r.chars().skip(col).any(|c| "▄▀█▌▐".contains(c))),
            "mascot inside the text column at 80x24: {all}"
        );
        let empty = rows
            .iter()
            .find(|r| r.contains("nothing to inspect yet"))
            .expect("empty state");
        assert!(empty.trim_end().ends_with('…'), "{empty}");
        assert!(empty.contains("an agent shows here once"), "{empty}");
        assert!(!empty.contains("sta"), "cut on a word: {empty}");
        // With a recorded agent, the form and Recent have priority over
        // the extra antenna row of the welcome branding.
        app.tasks.push(task(fin(Some(0))));
        let rows = screen_rows(&mut app, 80, 24);
        let all = rows.join("\n");
        assert!(all.contains("Recent"), "{all}");
        assert!(!all.contains("you alr"), "no cut subtitle: {all}");
        assert!(all.contains("Enter launch"), "{all}");
        assert!(!all.contains("records every tool call"), "{all}");
    }

    #[test]
    fn the_first_run_line_shows_only_with_no_history() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        let all = screen_rows(&mut app, 120, 40).join("\n");
        assert!(
            all.contains("run an engine here")
                && all.contains("its tool calls show in the governance column"),
            "{all}"
        );
        app.tasks.push(task(fin(Some(0))));
        let all = screen_rows(&mut app, 120, 40).join("\n");
        assert!(!all.contains("records every tool call"), "{all}");
        assert_eq!(first_run_lines(200), vec![FIRST_RUN.to_string()]);
        let two = first_run_lines(60);
        assert_eq!(two.len(), 2);
        assert!(two.iter().all(|l| l.width() <= 60), "{two:?}");
        let _ = OFF;
    }

    #[test]
    fn form_hints_drop_whole_hints_to_fit() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let wide = text(&form_hints(true, 100, ON));
        assert!(
            wide.contains("Shift-Tab back") && wide.contains("←/→ engine"),
            "{wide}"
        );
        let narrow = text(&form_hints(true, 55, ON));
        assert!(!narrow.contains('…'), "{narrow}");
        assert!(
            narrow.contains("Enter launch") && narrow.contains("Esc close"),
            "{narrow}"
        );
        assert!(!narrow.contains("Shift-Tab"), "{narrow}");
        assert!(form_hints(true, 55, ON).width() <= 55);
    }

    #[test]
    fn the_80x24_split_form_keeps_its_border_and_hint_row() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.screen = Some(std::sync::Arc::new(std::sync::Mutex::new(
            vt100::Parser::new(10, 50, 0),
        )));
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id), None];
        app.focus = 1;
        app.open_form();
        let rows = screen_rows(&mut app, 80, 24);
        let all = rows.join("\n");
        assert!(all.contains(" new agent "), "boxed: {all}");
        assert!(all.contains(" name "), "the name field: {all}");
        assert!(all.contains("Enter launch"), "hint row: {all}");
        assert!(all.contains("╰"), "bottom border: {all}");
    }

    /// An app with two live agents in two panes (the first focused), each
    /// with a screen; returns their ids.
    fn two_pane_app() -> (App, Uuid, Uuid) {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut ids = Vec::new();
        for (i, name) in ["fix login", "docs pass"].iter().enumerate() {
            let mut t = task(TaskState::Running {
                since: std::time::Instant::now(),
            });
            t.name = (*name).into();
            t.seq = i as u64;
            t.screen = Some(std::sync::Arc::new(std::sync::Mutex::new(
                vt100::Parser::new(10, 40, 0),
            )));
            ids.push(t.id);
            app.tasks.push(t);
        }
        app.tiles = vec![Some(ids[0]), Some(ids[1])];
        app.focus = 0;
        app.selected = Some(ids[0]);
        (app, ids[0], ids[1])
    }

    fn mouse(
        kind: crossterm::event::MouseEventKind,
        x: u16,
        y: u16,
    ) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    fn left_down() -> crossterm::event::MouseEventKind {
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
    }

    #[test]
    fn a_click_paints_a_whole_frame_in_the_same_iteration() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (mut app, _, b) = two_pane_app();
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let mut shape = Vec::new();
        crate::paint(&mut term, &mut app, &mut shape).unwrap();
        let (x, y) = (0..40u16)
            .flat_map(|y| (0..33u16).map(move |x| (x, y)))
            .find(|&(x, y)| app.hit(x, y) == Some(Target::RailCard(b)))
            .expect("bravo's card");
        app.dirty.store(false, std::sync::atomic::Ordering::Release);
        app.on_event(crossterm::event::Event::Mouse(mouse(left_down(), x, y)));
        assert!(app.dirty.load(std::sync::atomic::Ordering::Acquire));
        // The rail changed shape: the clear and the whole frame come in
        // one paint, never a clear alone.
        shape.clear();
        crate::paint(&mut term, &mut app, &mut shape).unwrap();
        let buf = term.backend().buffer().clone();
        let rows: Vec<String> = (0..40)
            .map(|y| (0..120).map(|x| buf[(x, y)].symbol().to_string()).collect())
            .collect();
        let all = rows.join("\n");
        assert!(rows[0].contains("GovRun"), "{all}");
        assert!(
            all.contains("docs pass") && all.contains("fix login"),
            "{all}"
        );
        assert_eq!(app.focus, 1);
    }

    #[test]
    fn the_strip_lists_every_running_agent_hidden_ones_dimmed() {
        let (mut app, a, _) = two_pane_app();
        app.tiles = vec![Some(a)];
        let (line, tabs) = tab_strip(&app, 87, ON);
        let s = text(&line);
        assert!(s.contains("fix login") && s.contains("docs pass"), "{s}");
        let hidden = tabs
            .iter()
            .find_map(|(_, _, t)| match t {
                Target::HiddenTab(id) => Some(*id),
                _ => None,
            })
            .expect("a hidden tab");
        let name = line
            .spans
            .iter()
            .find(|s| s.content == "docs pass")
            .unwrap();
        assert_eq!(name.style.fg, ON.muted().fg, "dimmed");
        // A click brings it into the focused tile.
        app.click(Some(Target::HiddenTab(hidden)));
        assert_eq!(app.tiles, vec![Some(hidden)]);
    }

    #[test]
    fn watch_rows_name_the_engine_once_and_the_filter_is_labelled() {
        assert_eq!(
            started_subject("opencode", "opencode/big-pickle"),
            "started · opencode/big-pickle"
        );
        assert_eq!(
            started_subject("claude-code", "sonnet"),
            "started · claude-code · sonnet"
        );
        assert_eq!(started_subject("codex", ""), "started · codex");
        assert_eq!(watch_filter_label("alpha", 40), "filter · alpha");
        let label = watch_filter_label("run the shell command now please", 24);
        assert!(
            label.starts_with("filter · ") && label.width() <= 24,
            "{label}"
        );
    }

    #[test]
    fn done_cards_say_how_long_ago() {
        let now = Utc::now();
        assert_eq!(age_text(now, now), "just now");
        assert_eq!(
            age_text(now - chrono::Duration::seconds(185), now),
            "3 min ago"
        );
        assert_eq!(age_text(now - chrono::Duration::hours(5), now), "5 h ago");
        assert_eq!(age_text(now - chrono::Duration::days(2), now), "2 d ago");
        let mut t = task(fin(Some(129)));
        t.stopped_by_user = true;
        t.finished_at = Some(now - chrono::Duration::seconds(185));
        let lines = rail_lines(&t, false, 32, false, ON);
        assert!(
            text(&lines[1]).contains("stopped by you · 3 min ago"),
            "{}",
            text(&lines[1])
        );
    }

    #[test]
    fn the_column_never_ends_a_row_in_an_ellipsis() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for enforced in [true, false] {
            let mut t = crate::test_support::governed_task(enforced);
            t.name = "run the shell command and report back".into();
            for w in [32usize, 36] {
                let mut rows: Vec<String> =
                    column_header(Some(&t), w, ON).iter().map(text).collect();
                assert_eq!(rows.len(), 1, "the header is one row");
                assert!(rows[0].contains("run the"), "{rows:?}");
                rows.extend(column_lines(Some(&t), false, w, ON).iter().map(text));
                rows.extend(column_lines(Some(&t), true, w, ON).iter().map(text));
                // A target may be clipped from the left (`…main.rs`);
                // no row ends in `…` and no word is cut at its end.
                for r in &rows[1..] {
                    let words = r
                        .trim_end()
                        .trim_end_matches(|c: char| c.is_ascii_digit() || c == ':');
                    assert!(!words.trim_end().ends_with('…'), "{w}: {r:?}");
                    assert!(
                        r.split_whitespace().all(|x| !x.ends_with('…')),
                        "{w}: {r:?}"
                    );
                    assert!(r.width() <= w, "{w}: {r:?}");
                }
                assert!(
                    rows.iter()
                        .any(|r| r.trim().starts_with(&counter_phrase(&t))),
                    "{rows:?}"
                );
            }
        }
    }

    #[test]
    fn every_pane_foot_keeps_the_time_and_never_a_count() {
        let start = Utc::now() - chrono::Duration::seconds(65);
        let mut t = task(TaskState::Idle {
            since: std::time::Instant::now(),
        });
        t.started_at = Some(start);
        t.tool_calls = 3;
        t.deny = 1;
        t.enforced = Some(true);
        for w in 40..=120usize {
            let (l, r) = pane_foot(
                &t,
                std::path::Path::new("/w/a-rather-long-workspace-name"),
                Some("main*"),
                w,
                ON,
            );
            let (l, r) = (text(&l), text(&r));
            assert!(l.contains("01:0") && !l.contains("idle"), "{w}: {l}|{r}");
            // The count lives in the status line and the column: never
            // here (`N checked · M blocked` once in the tile).
            assert!(
                !r.contains("checked") && !r.contains("blocked"),
                "{w}: {l}|{r}"
            );
            assert!(
                r.contains("approvals on") || r.contains("enf") || r.is_empty(),
                "{w}: {l}|{r}"
            );
            assert!(l.width() + r.width() <= w, "{w}: {l}|{r}");
            assert!(!r.contains("·  "), "{w}: {r}");
        }
        // A stopped agent in a 2x2 tile at 120x40 (a 39-column foot).
        let mut done = task(fin(Some(129)));
        done.stopped_by_user = true;
        done.started_at = Some(start);
        done.finished_at = Some(start + chrono::Duration::seconds(132));
        done.tool_calls = 1;
        done.enforced = Some(true);
        let line = text(&pane_foot_line(
            &done,
            std::path::Path::new("/w/x"),
            None,
            39,
            ON,
        ));
        // The state word is the title's; the foot keeps the time.
        assert!(
            line.contains("02:12") && !line.contains("stopped by you"),
            "{line}"
        );
        assert!(!line.contains("1 checked"), "{line}");
    }

    #[test]
    fn without_colour_waiting_has_its_own_glyph_and_the_bar_is_plain() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Idle {
            since: std::time::Instant::now(),
        });
        t.waiting = Some("Proceed?".into());
        assert_eq!(glyph_in(&t, ON), WAITING_GLYPH, "one shape with colour");
        assert_eq!(glyph_in(&t, OFF), WAITING_GLYPH, "and without");
        let legend: String = legend_lines(40, false, OFF).iter().map(text).collect();
        assert!(legend.contains("◔ waiting"), "{legend}");
        let card = rail_lines(&t, true, 32, false, OFF);
        for (i, line) in card.iter().enumerate() {
            let bar = &line.spans[0];
            assert_eq!(bar.content, if i == 0 { "▸" } else { " " });
            assert!(bar.style.add_modifier.is_empty(), "{:?}", bar.style);
        }
        assert!(!OFF.header_bar().add_modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn the_tab_strip_names_each_pane_and_ends_in_new() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (mut app, a, b) = two_pane_app();
        let (line, tabs) = tab_strip(&app, 87, ON);
        let s = text(&line);
        assert_eq!(s.trim_end(), " ● fix login   ● docs pass   + new");
        assert_eq!(
            tabs.iter().map(|t| t.2).collect::<Vec<_>>(),
            vec![Target::Tab(0), Target::Tab(1), Target::NewTab]
        );
        let focused = line
            .spans
            .iter()
            .find(|s| s.content == "fix login")
            .unwrap();
        assert!(focused.style.add_modifier.contains(Modifier::UNDERLINED));
        let other = line
            .spans
            .iter()
            .find(|s| s.content == "docs pass")
            .unwrap();
        assert!(!other.style.add_modifier.contains(Modifier::UNDERLINED));
        let new = line
            .spans
            .iter()
            .find(|s| s.content.contains("+ new"))
            .unwrap();
        assert_eq!(new.style, ON.muted());
        // Beside the full rail there is no strip: the rail lists the
        // agents, and the workspace row over the panes is the panes'.
        let rows = screen_rows(&mut app, 120, 40);
        assert!(!rows[1].contains("+ new"), "{}", rows[1]);
        assert!(rows[1].contains("╭ Agents ─"), "{}", rows[1]);
        assert!(rows[2].contains("2 running · 0 done"), "{}", rows[2]);
        assert!(!rows[2].contains("Agents ("), "{}", rows[2]);
        // The rail makes way for a native-harness tile: the strip then
        // lists them (the agent in the tile, the other dimmed), and `+ new`.
        native_lone_tile(&mut app, a);
        let rows = screen_rows(&mut app, 120, 40);
        assert!(
            rows[1].contains("● fix login   ● docs pass   + new"),
            "{}",
            rows[1]
        );
        assert!(!rows.iter().any(|l| l.contains("Agents (")), "{rows:?}");
        // Zoom hides the strip.
        app.zoom = true;
        let rows = screen_rows(&mut app, 120, 40);
        assert!(!rows[1].contains("+ new"), "{}", rows[1]);
        let _ = b;
    }

    /// Makes agent `a` of a [`two_pane_app`] the native harness alone in
    /// the only tile: at 120 columns the rail hides and the strip shows.
    fn native_lone_tile(app: &mut App, a: Uuid) {
        for t in &mut app.tasks {
            if t.id == a {
                t.engine = EngineId::Native;
            }
        }
        app.tiles = vec![Some(a)];
        app.focus = 0;
        app.selected = Some(a);
    }

    #[test]
    fn hits_find_rail_rows_tabs_chips_and_panes() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 40u16), (80, 24)] {
            let (mut app, a, b) = two_pane_app();
            let drawn = screen_rows(&mut app, w, h);
            // Rail, inside its light frame (one row and column in, none on
            // the bare layout): the frame row, the AGENTS label, the
            // workspace heading, then the first card's three rows.
            let o = u16::from(drawn[1].contains("╭ Agents ─"));
            assert_eq!(o, u16::from(w >= 120), "{w}x{h}: {}", drawn[1]);
            assert_eq!(app.hit(3, 1), Some(Target::Rail), "{w}x{h}");
            assert_eq!(app.hit(3, 1 + o), Some(Target::Rail), "{w}x{h}");
            assert_eq!(app.hit(3, 2 + o), Some(Target::Rail), "{w}x{h}");
            // A card with nothing counted is two rows (no zero counter).
            for y in 3 + o..=4 + o {
                assert_eq!(app.hit(3, y), Some(Target::RailCard(a)), "{w}x{h} y{y}");
            }
            assert_eq!(app.hit(3, 6 + o), Some(Target::RailCard(b)), "{w}x{h}");
            if o == 1 {
                // The frame's own column is the rail, never a card.
                assert_eq!(app.hit(0, 3), Some(Target::Rail), "{w}x{h}");
            }
            // No strip beside the rail: row 1 of the workspace is nothing
            // clickable but the rail's own.
            let ws_x = layout::rail_width(w) + 1;
            assert!(
                !matches!(app.hit(ws_x + 2, 1), Some(Target::Tab(_) | Target::NewTab)),
                "{w}x{h}: {:?}",
                app.hit(ws_x + 2, 1)
            );
            // Footer chips: `n new` (right of the focused agent's model
            // line) and `q quit` are there, under their words.
            let rows = screen_rows(&mut app, w, h);
            let foot = &rows[usize::from(h - 1)];
            let n_x = foot.find("n new").map(|i| foot[..i].chars().count() as u16);
            assert_eq!(
                n_x.and_then(|x| app.hit(x, h - 1)),
                Some(Target::Footer(FooterKey::Key('n'))),
                "{foot}"
            );
            assert!(
                (0..w).any(|x| app.hit(x, h - 1) == Some(Target::Footer(FooterKey::Key('q')))),
                "{w}x{h}"
            );
            // Panes: inside each pane's terminal area.
            let (i0, r0) = app.pane_rects[0];
            let (i1, r1) = app.pane_rects[1];
            assert_eq!(app.hit(r0.x + 1, r0.y + 1), Some(Target::Pane(i0)));
            assert_eq!(app.hit(r1.x + 1, r1.y + 1), Some(Target::Pane(i1)));
            assert_eq!(app.hit(w + 5, 0), None);
            // The native harness alone in the tile: the rail makes way and
            // the strip's tabs are on row 1, from the left edge.
            native_lone_tile(&mut app, a);
            screen_rows(&mut app, w, h);
            assert_eq!(app.hit(2, 1), Some(Target::Tab(0)), "{w}x{h}");
            let new_x = (0..w)
                .find(|&x| app.hit(x, 1) == Some(Target::NewTab))
                .expect("new tab");
            assert!(new_x > 20);
            assert!(
                !(0..w).any(|x| app.hit(x, 1) == Some(Target::Rail)),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn a_click_on_a_rail_row_or_tab_selects_and_leaves_terminal_mode() {
        let (mut app, a, b) = two_pane_app();
        screen_rows(&mut app, 120, 40);
        app.typing = true;
        app.on_mouse(mouse(left_down(), 3, 8));
        assert_eq!(app.selected, Some(b));
        assert_eq!(app.focus, 1, "its pane is focused");
        assert!(!app.typing, "a rail click leaves terminal mode");
        // A click inside a live pane focuses it and gives it the keys,
        // as Enter does.
        screen_rows(&mut app, 120, 40);
        let (i0, r0) = app.pane_rects[0];
        app.on_mouse(mouse(left_down(), r0.x + 2, r0.y + 2));
        assert_eq!((app.focus, app.selected), (i0, Some(a)));
        assert_eq!(app.typing, app.focused_live().is_some());
        // With the native harness alone in the tile the strip lists the
        // agents: a tab click selects, `+ new` opens the form, and a
        // footer chip runs its key.
        native_lone_tile(&mut app, a);
        screen_rows(&mut app, 120, 40);
        app.typing = true;
        app.on_mouse(mouse(left_down(), 2, 1));
        assert_eq!((app.focus, app.selected), (0, Some(a)));
        assert!(!app.typing, "a tab click leaves terminal mode");
        let new_x = (0..120)
            .find(|&x| app.hit(x, 1) == Some(Target::NewTab))
            .unwrap();
        app.on_mouse(mouse(left_down(), new_x, 1));
        assert!(app.form.is_some());
        app.form = None;
        let rows = screen_rows(&mut app, 120, 40);
        let n_x = rows[39]
            .find("n new")
            .map(|i| rows[39][..i].chars().count() as u16);
        app.on_mouse(mouse(left_down(), n_x.expect("the chip"), 39));
        assert!(app.form.is_some(), "the `n new` chip opens the form");
        let _ = b;
    }

    #[test]
    fn a_click_in_the_focused_pane_while_typing_goes_to_the_agent() {
        let (mut app, a, _) = two_pane_app();
        let screen = app.tasks[0].screen.clone().unwrap();
        // The agent asks for button reports in SGR form.
        screen.lock().unwrap().process(b"\x1b[?1000h\x1b[?1006h");
        screen_rows(&mut app, 120, 40);
        app.typing = true;
        let (_, r0) = app.pane_rects[0];
        app.on_mouse(mouse(left_down(), r0.x + 2, r0.y + 1));
        app.on_mouse(mouse(
            crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            r0.x + 2,
            r0.y + 1,
        ));
        assert_eq!(
            app.sent,
            vec![b"\x1b[<0;3;2M".to_vec(), b"\x1b[<0;3;2m".to_vec()]
        );
        assert_eq!(app.selected, Some(a));
        // Without mouse reports asked for, the click stays with the view.
        app.sent.clear();
        screen.lock().unwrap().process(b"\x1b[?1000l");
        app.on_mouse(mouse(left_down(), r0.x + 2, r0.y + 1));
        assert!(app.sent.is_empty());
    }

    #[test]
    fn hover_tints_what_is_under_the_pointer_and_never_focuses() {
        let (mut app, _, b) = two_pane_app();
        screen_rows(&mut app, 120, 40);
        app.on_mouse(mouse(crossterm::event::MouseEventKind::Moved, 3, 8));
        assert_eq!(app.hover, Some(Target::RailCard(b)));
        assert_ne!(app.selected, Some(b), "hover never selects");
        let order = app.order();
        let block = rail_block_full(&app, &order, 32, false, ON);
        let hovered = &block.lines[block
            .targets
            .iter()
            .position(|t| *t == Some(Target::RailCard(b)))
            .unwrap()];
        assert!(hovered.spans.iter().all(|s| s.style.bg == ON.hover().bg));
        // Off the rail, the highlight goes.
        let (i1, r1) = app.pane_rects[1];
        app.on_mouse(mouse(
            crossterm::event::MouseEventKind::Moved,
            r1.x + 1,
            r1.y + 1,
        ));
        assert_eq!(app.hover, Some(Target::Pane(i1)));
        let rows = screen_rows(&mut app, 120, 40);
        assert!(rows.len() == 40);
        app.on_mouse(mouse(crossterm::event::MouseEventKind::Moved, 40, 0));
        assert_eq!(app.hover, None);
        // Without colour the highlight is bold, never reverse video.
        assert!(!OFF.hover().add_modifier.contains(Modifier::REVERSED));
        assert!(OFF.hover().add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn the_launcher_form_omits_large_mascot_at_common_sizes() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        let rows = screen_rows(&mut app, 120, 40);
        let all = rows.join("\n");
        assert!(all.contains(&brand_top(&app.version, app.palette)), "{all}");
        assert!(all.contains(govrun_tui::BYLINE), "{all}");
        assert!(
            all.contains(LAUNCHER_FACE[1]) || all.contains(LAUNCHER_FACE_ASCII[1]),
            "{all}"
        );
        assert!(all.contains(" name "), "{all}");
        assert!(all.contains("Enter launch"), "{all}");
        assert!(!all.contains("▗▄▄▄▄▖"), "{all}");
        // 80x24: the same wordmark, form, and hint fit.
        let rows = screen_rows(&mut app, 80, 24);
        let all = rows.join("\n");
        assert!(all.contains(&brand_top(&app.version, app.palette)), "{all}");
        assert!(all.contains(govrun_tui::BYLINE), "{all}");
        assert!(
            all.contains(LAUNCHER_FACE[3]) || all.contains(LAUNCHER_FACE_ASCII[3]),
            "{all}"
        );
        assert!(all.contains(" name "), "{all}");
        assert!(all.contains("Enter launch"), "{all}");
        assert!(!all.contains("▗▄▄▄▄▖"), "{all}");
        assert_eq!(rows.len(), 24);
        assert!(rows.iter().all(|r| r.width() <= 80));
        // The plan keeps the form, then adds the wordmark and spacing.
        let p = welcome_plan(19, 5, 1);
        assert_eq!((p.banner, p.gaps), (true, false));
        let p = welcome_plan(30, 5, 0);
        assert_eq!((p.banner, p.gaps), (true, true));
        let p = welcome_plan(12, 5, 0);
        assert!(!p.banner);
    }

    #[test]
    fn governance_is_a_right_column_from_120_columns() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let mut t = crate::test_support::governed_task(true);
        t.name = "fix login".into();
        let id = t.id;
        app.tasks.push(t);
        app.tiles = vec![Some(id)];
        app.selected = Some(id);
        for (w, h, cw) in [(120u16, 40u16, 32usize), (160, 50, 36)] {
            let rows = screen_rows(&mut app, w, h);
            let col_x = (w as usize) - cw;
            // The column's text inside its light frame's sides.
            let col: Vec<String> = rows
                .iter()
                .map(|r| {
                    let c = r.chars().skip(col_x).collect::<String>();
                    c.trim_start_matches('│').trim_end_matches('│').to_string()
                })
                .collect();
            // The frame starts on the tiles' top border row: index from
            // the row above it.
            let frame = col
                .iter()
                .position(|c| c.starts_with("╭ governance"))
                .expect("frame");
            let col = col[frame - 1..].to_vec();
            // The light frame's title says governance; no row under the
            // visor names the harness and the repo.
            assert!(
                col[1].starts_with("╭ governance ─"),
                "{w}x{h}: {:?}",
                col[1]
            );
            // The Warden's one-row slot.
            assert!(col[2].contains("ask · Edit"), "{w}x{h}: {col:?}");
            assert!(
                !col.iter().any(|l| l.contains("GovRun harness")),
                "{w}x{h}: {col:?}"
            );
            assert!(!col.iter().any(|l| l.contains("Governance")), "{col:?}");
            let at = |s: &str| {
                col.iter()
                    .position(|l| l.contains(s))
                    .unwrap_or_else(|| panic!("{s} at {w}x{h}: {col:#?}"))
            };
            // Two calls settled (the shell call ran, the write was
            // blocked); the ask and the running read are rows, not yet
            // checked.
            let order = [
                "2 checked · 1 blocked",
                "Context & Cost",
                "context window",
                "Tool Calls (4)",
                "─ Egress ─",
                "Approval Inbox (1)",
            ];
            let pos: Vec<usize> = order.iter().map(|s| at(s)).collect();
            assert!(pos.windows(2).all(|p| p[0] < p[1]), "{pos:?}");
            // One call per row, in transcript order (oldest first, as the
            // drawer lists them), worded as the transcript: the shell call
            // first, the running read last, as the waiting indicator.
            let calls = at("Tool Calls");
            assert!(
                col[calls + 1].contains("● Bash · ls · no rule"),
                "{:?}",
                col[calls + 1]
            );
            // The running read is the in-flight row: still, `◦`.
            // (Inside the frame the target may give way from the left.)
            let running = at("◦ Read · ");
            assert!(col[running].contains("ain.rs"), "{}", col[running]);
            assert!(running > at("✗ Write · blocked"), "{col:?}");
            assert!(running < at("─ Egress"), "{col:?}");
            // The reason goes inline where it fits (36 columns), else on
            // its own rows under the word: never cut with `…`.
            let block = at("✗ Write · blocked");
            assert!(col[block].contains("Write"), "{}", col[block]);
            assert!(
                col[block].contains("blocked · no writes to /etc")
                    || col[block + 1].trim() == "no writes to /etc",
                "{} / {}",
                col[block],
                col[block + 1]
            );
            assert!(
                col.iter().any(|l| l.contains("◦ Edit · waiting for you")),
                "{col:?}"
            );
            assert!(
                col.iter().any(|l| l.contains("● Bash · ls · no rule")),
                "{col:?}"
            );
            assert!(!col.iter().any(|l| l.contains("Block")), "{col:?}");
            // The watch table is under the panes when `w` shows it, never
            // in the column; hidden by default.
            let all = rows.join("\n");
            assert!(!all.contains("Watch ("), "{all}");
            assert!(
                !rows.iter().any(|r| r.contains("Governance   Events")),
                "no governance tab under the panes: {all}"
            );
            assert!(rows.iter().all(|r| r.width() == w as usize));
        }
        // `g` hides the column where it fits, and brings it back.
        app.cols = 120;
        app.on_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('g'),
                crossterm::event::KeyModifiers::NONE,
            ),
        ));
        let rows = screen_rows(&mut app, 120, 40);
        assert!(!rows[1].contains("Governance ·"), "{}", rows[1]);
        // Collapsed: the header strip says it, no drawer under the tiles.
        assert!(rows[0].contains("governance · 2 checked"), "{}", rows[0]);
        assert!(!rows.iter().any(|r| r.contains("Governance   Events")));
        app.column_on = true;
        // Narrower than 120: no column, the governance tab and pane foot.
        let rows = screen_rows(&mut app, 100, 30);
        let all = rows.join("\n");
        assert!(!all.contains("Governance ·"), "{all}");
        assert!(all.contains("Governance   Events"), "{all}");
        assert!(all.contains("2 checked"), "the pane foot summary: {all}");
    }

    #[test]
    fn a_focused_form_footer_lists_the_form_keys_only() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.open_form();
        let home = text(&footer_line(&app, 160));
        assert!(
            home.contains("Enter launch  Tab next field  ←/→ engine  Esc close"),
            "{home}"
        );
        assert!(home.contains("Esc then q quits"), "{home}");
        let rest = home.replace("Esc then q quits", "");
        for swallowed in [
            "n new",
            "s split",
            "x stop",
            "g governance",
            "? keys",
            "q quit",
        ] {
            assert!(!rest.contains(swallowed), "{swallowed} in {home}");
        }
        // The `n` form over a running agent: the form keys, no quit.
        let (mut app, _, _) = two_pane_app();
        app.open_form();
        let over = text(&footer_line(&app, 160));
        assert!(
            over.contains("Esc close") && !over.contains("quits"),
            "{over}"
        );
        assert!(!over.contains("n new"), "{over}");
        // The help overlay swallows keys too.
        app.form = None;
        app.help_open = true;
        let help = text(&footer_line(&app, 120));
        assert!(
            help.contains("close help") && help.contains("q quit"),
            "{help}"
        );
        assert!(!help.contains("s split"), "{help}");
    }

    #[test]
    fn the_column_keeps_an_agent_while_one_runs() {
        let (mut app, a, b) = two_pane_app();
        app.focus_first_for_test();
        assert_eq!(app.inspected_task().map(|t| t.id), Some(a));
        // No tile focused on an agent: the last one stays.
        app.selected = None;
        assert_eq!(app.inspected_task().map(|t| t.id), Some(a));
        app.last_inspected = None;
        assert_eq!(
            app.inspected_task().map(|t| t.id),
            Some(a),
            "else the first running agent"
        );
        // `c` clears finished agents only; the column keeps the running one.
        let mut done = task(fin(Some(0)));
        done.name = "old".into();
        let done_id = done.id;
        app.tasks.push(done);
        app.tiles[1] = Some(done_id);
        app.focus = 1;
        app.selected = Some(done_id);
        app.last_inspected = Some(a);
        app.clear_rail();
        assert!(app.tasks.iter().all(|t| t.id != done_id));
        assert_eq!(app.tiles, vec![Some(a)], "the cleared tile closed");
        assert!(app.inspected_task().is_some_and(|t| t.id == a || t.id == b));
        let rows = screen_rows(&mut app, 160, 50);
        let all = rows.join("\n");
        assert!(!all.contains("nothing to inspect yet"), "{all}");
        // Only with no agent at all does the column ask for one.
        app.tasks.clear();
        app.tiles = vec![None];
        app.selected = None;
        app.last_inspected = None;
        assert!(app.inspected_task().is_none());
    }

    #[test]
    fn the_title_says_the_state_word_and_the_foot_the_time_at_every_width() {
        let start = Utc::now() - chrono::Duration::seconds(75);
        let now = std::time::Instant::now();
        let mut states = vec![
            task(TaskState::Running { since: now }),
            task(TaskState::Idle { since: now }),
            task(TaskState::Elsewhere),
            task(fin(Some(0))),
            task(fin(Some(2))),
            task(fin(None)),
        ];
        let mut waiting = task(TaskState::Idle { since: now });
        waiting.waiting = Some("Proceed?".into());
        states.push(waiting);
        let mut stopped = task(fin(Some(143)));
        stopped.stopped_by_user = true;
        states.push(stopped);
        let mut orphan = task(fin(None));
        orphan.orphaned = true;
        states.push(orphan);
        for mut t in states {
            t.started_at = Some(start);
            t.finished_at = Some(start + chrono::Duration::seconds(60));
            let word = tile_state_word(&t);
            for w in 38..=120usize {
                let title = text(&stage_tab(Some(&t), true, None, w + 2, ON));
                let foot = text(&pane_foot_line(
                    &t,
                    std::path::Path::new("/w/proj"),
                    None,
                    w,
                    ON,
                ));
                assert!(title.contains(&word), "{w}: title {title:?} lacks {word:?}");
                // The foot says the branch and the time, never the state.
                assert!(!foot.contains(&word), "{w}: foot {foot:?} has {word:?}");
                // The elapsed time is always in the foot.
                assert!(
                    foot.contains(&elapsed_text(&t)),
                    "{w}: foot {foot:?} lacks the time"
                );
            }
        }
    }

    #[test]
    fn three_tiles_in_a_grid_hint_at_the_free_quarter_and_the_column_steps_aside() {
        let (mut app, _, _) = two_pane_app();
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.name = "third".into();
        t.seq = 2;
        let id = t.id;
        app.tasks.push(t);
        app.tiles.push(Some(id));
        let rows = screen_rows(&mut app, 160, 50);
        let all = rows.join("\n");
        assert!(all.contains(FREE_QUARTER_HINT), "{all}");
        // At 160 three tiles beside the column would be under 56 columns:
        // it collapses and the footer says why.
        assert!(!app.column_shown(160));
        assert!(
            all.contains("column hidden · tiles need the width"),
            "{all}"
        );
        assert!(
            app.pane_rects
                .iter()
                .all(|(_, r)| r.width + 2 >= crate::layout::MIN_TILE_COLS)
        );
    }

    #[test]
    fn the_watch_height_never_follows_the_row_count() {
        let (mut app, a, _) = two_pane_app();
        app.set_terminal_size(120, 40);
        let before = app.watch_height();
        if let Some(t) = app.tasks.iter_mut().find(|t| t.id == a) {
            for _ in 0..20 {
                t.events.push(ev(bash_done()));
            }
        }
        assert_eq!(app.watch_height(), before);
        app.selected = None;
        assert_eq!(app.watch_height(), before);
    }

    #[test]
    fn the_rule_count_is_always_said() {
        let mut t = crate::test_support::governed_task(true);
        t.enforced = Some(true);
        t.guard_plugin = false;
        t.events
            .retain(|e| !matches!(e.kind, EventKind::VerdictUnavailable { .. }));
        t.app_rules = None;
        assert_eq!(governance_text(&t), "enforced · rules unknown");
        // The native harness enforces its policy file when the app has
        // no rules for it: the file is named, never `rules unknown`.
        t.engine = EngineId::Native;
        assert_eq!(governance_text(&t), "enforced · .govrun/policy.toml");
        t.engine = EngineId::ClaudeCode;
        t.app_rules = Some(12);
        assert_eq!(governance_text(&t), "enforced · 12 rules");
        t.app_rules = Some(0);
        assert_eq!(governance_text(&t), "enforced · 0 rules");
    }

    #[test]
    fn watch_outcomes_use_the_column_words() {
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        let observed = with_events(task(run), vec![bash_started(), bash_done()]);
        let rows = watch_rows(&observed);
        assert_eq!(rows.last().unwrap().outcome, "recorded");
        let mut enforced = with_events(
            task(run),
            vec![
                verdict_on("Bash", VerdictKind::Allow),
                bash_done(),
                bash_done(),
            ],
        );
        enforced.enforced = Some(true);
        let outs: Vec<String> = watch_rows(&enforced)
            .into_iter()
            .filter(|r| r.kind == "tool")
            .map(|r| r.outcome)
            .collect();
        assert_eq!(outs, vec!["allow".to_string(), "no rule".to_string()]);
        assert!(
            !watch_rows(&enforced)
                .iter()
                .any(|r| r.outcome.starts_with("ran"))
        );
    }

    #[test]
    fn help_fits_80x24_with_the_round_seven_keys() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut app = App::new(crate::test_support::context(), (20, 60));
        app.help_open = true;
        let rows = screen_rows(&mut app, 80, 24);
        let all = rows.join("\n");
        for key in ["n ", "s ", "x ", "g ", "↑/↓", "Ctrl-G", "? ", "q "] {
            assert!(all.contains(key), "{key:?}: {all}");
        }
        // One vocabulary with the footer: no second set of keys, no
        // "terminal mode", no mouse notes.
        for gone in [
            "j k",
            "← → ↑ ↓",
            "events feed",
            "Done in the rail",
            "clear finished",
            "erminal mode",
            "Mouse",
            "8 or 16",
            "zoom",
        ] {
            assert!(!all.contains(gone), "{gone:?}: {all}");
        }
        let inner = usize::from(help_box_width(80)) - 2;
        let texts: Vec<String> = help_lines(inner, false, ON).iter().map(text).collect();
        assert!(texts.len() + 2 <= 22, "fits 80x24: {}", texts.len());
    }

    #[test]
    fn help_is_the_footers_keys_wrapped_to_the_box_and_never_clipped() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        for (w, h) in [(120u16, 30u16), (140, 44), (80, 24)] {
            let mut app = App::new(crate::test_support::context(), (20, 60));
            app.help_open = true;
            let rows = screen_rows(&mut app, w, h);
            let all = rows.join("\n");
            let inner = usize::from(help_box_width(w)) - 2;
            let lines = help_lines(inner, false, ON);
            assert!(lines.len() > HELP_KEYS.len(), "the long rows wrap");
            for line in &lines {
                let t = text(line);
                assert!(line.width() <= inner, "{w}x{h}: {t:?}");
                assert!(!t.ends_with('…'), "{w}x{h}: {t:?}");
                // Every row shows whole on the screen: nothing cut at
                // the box's edge (`…(terminal mode); Ctr`).
                assert!(
                    rows.iter().any(|r| r.contains(t.trim_end())),
                    "{w}x{h}: {t:?} not whole on screen:\n{all}"
                );
            }
            // The long rows wrap on a word; their ends are whole.
            assert!(all.contains("comes back here"), "{all}");
            assert!(all.contains("exits at once"), "{all}");
            assert!(all.contains("(Enter too)"), "{all}");
            // The footer's keys, then the two it has no room for.
            let keys: Vec<&str> = HELP_KEYS.iter().map(|(k, _)| *k).collect();
            assert_eq!(
                keys,
                [
                    "n",
                    "s",
                    "x",
                    "r",
                    "t / a",
                    "g  [ ]",
                    "↑/↓ Tab",
                    "Ctrl-G",
                    "?",
                    "q"
                ]
            );
        }
    }

    #[test]
    fn a_short_tile_scrolls_the_done_card_in_its_order() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(fin(Some(0)));
        t.name = "old".into();
        let labels: Vec<String> = summary_lines(&t, true, ON)
            .iter()
            .map(text)
            .filter_map(|l| l.split_whitespace().next().map(str::to_string))
            .filter(|w| w.starts_with(|c: char| c.is_ascii_uppercase()) && w.len() > 2)
            .collect();
        assert_eq!(
            labels,
            [
                "Agent",
                "State",
                "Tools",
                "Files",
                "Governance",
                "Duration",
                "Exit",
                "Model",
                "Spend",
                "Audit"
            ]
        );
        let lines = summary_lines(&t, true, ON);
        let n = lines.len();
        let (shown, max) = card_window(lines.clone(), 0, 6, 60, ON);
        assert_eq!(shown.len(), 6);
        assert!(
            text(&shown[5]).contains("more · wheel or ↑/↓"),
            "{}",
            text(&shown[5])
        );
        assert_eq!(max, n - 5);
        let (end, _) = card_window(lines.clone(), 99, 6, 60, ON);
        assert!(text(end.last().unwrap()).contains("Audit"));
        let (all, max) = card_window(lines, 0, 40, 60, ON);
        assert_eq!((all.len(), max), (n, 0));
    }

    #[test]
    fn context_and_cost_reads_the_native_context_line_else_not_tracked() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        let rows = |t: &ViewTask| -> Vec<String> {
            context_lines(t, 80, ON)
                .iter()
                .map(text)
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&t), vec![" context window: not tracked".to_string()]);
        t.events.push(ev(EventKind::ContextUsage {
            used: 82_000,
            window: 200_000,
            soft_cap_pct: 60,
            spills: 3,
            compactions: 0,
        }));
        assert_eq!(
            rows(&t),
            vec![" Context ▓▓▓▓▓░░░░░ 41% · 82k of 200k · compacts at 60% · 3 spilled".to_string()]
        );
        assert_eq!(context_lines(&t, 80, ON)[0].style, ON.muted());
        t.events.push(ev(EventKind::ContextUsage {
            used: 176_000,
            window: 200_000,
            soft_cap_pct: 60,
            spills: 3,
            compactions: 1,
        }));
        assert_eq!(context_lines(&t, 80, ON)[0].style, ON.warning());
        // Narrow column: wrapped, never wider than the column.
        for r in context_lines(&t, 30, ON).iter().map(text) {
            assert!(r.width() <= 31, "{r:?}");
        }
        let watch = watch_row(&ev(EventKind::ContextUsage {
            used: 82_000,
            window: 200_000,
            soft_cap_pct: 60,
            spills: 0,
            compactions: 0,
        }))
        .unwrap();
        assert_eq!(
            (watch.kind, watch.subject.as_str()),
            ("context", "41% · 82k of 200k")
        );
        let guide = watch_row(&ev(EventKind::GuideApplied {
            source: ".govrun/brief.md".into(),
            tokens: 120,
        }))
        .unwrap();
        assert_eq!(guide.kind, "guide");
    }

    #[test]
    fn lessons_applied_renders_a_muted_row() {
        let r = watch_row(&ev(EventKind::LessonsApplied {
            count: 3,
            tokens: 140,
            sessions: 5,
        }))
        .unwrap();
        assert_eq!(
            (r.kind, r.subject.as_str(), r.tone),
            ("lessons", "3 from 5 sessions", Tone::Neutral)
        );
        let one = watch_row(&ev(EventKind::LessonsApplied {
            count: 1,
            tokens: 40,
            sessions: 1,
        }))
        .unwrap();
        assert_eq!(one.subject, "1 from 1 session");
    }

    #[test]
    fn an_answered_native_ask_leaves_the_approval_inbox() {
        let own = |t: &ViewTask, kind| Event {
            task_id: t.id,
            ..ev(kind)
        };
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.apply(own(
            &t,
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Ask,
                rule: Some("policy rule 2".into()),
                reason: None,
            },
        ));
        let rows = |t: &ViewTask| -> Vec<String> {
            column_lines(Some(t), true, 40, ON)
                .iter()
                .map(text)
                .collect()
        };
        assert!(
            rows(&t).iter().any(|r| r.contains("Approval Inbox (1)")),
            "{:?}",
            rows(&t)
        );
        assert!(rows(&t).iter().any(|r| r.contains("bash · policy rule 2")));
        t.engine = govrun_core::EngineId::Native;
        let wide: Vec<String> = column_lines(Some(&t), true, 80, ON)
            .iter()
            .map(text)
            .collect();
        assert!(
            wide.iter()
                .any(|r| r.trim() == "answer y/n in the tile or approve in the SecureVector app"),
            "{wide:?}"
        );
        t.apply(own(
            &t,
            EventKind::AskResolved {
                ask_id: "c1".into(),
                answer: "allow".into(),
                via: None,
            },
        ));
        let after = rows(&t);
        assert!(
            after
                .iter()
                .any(|r| r.contains("Approval Inbox (0 · 1 answered)")),
            "{after:?}"
        );
        assert!(
            !after.iter().any(|r| r.contains("bash · policy rule 2")),
            "{after:?}"
        );
    }

    #[test]
    fn the_context_window_reads_as_the_harness_reads_it() {
        // The harness's own line says `3k of 1M`; the column says the same.
        assert_eq!(context_detail(3_000, 1_000_000), "0% · 3k of 1M");
        assert_eq!(context_detail(82_000, 200_000), "41% · 82k of 200k");
        assert_eq!(
            context_detail(3_000, 1_000_000),
            format!(
                "0% · {} of {}",
                govrun_core::tokens_k(3_000),
                govrun_core::tokens_k(1_000_000)
            )
        );
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.events.push(ev(EventKind::ContextUsage {
            used: 3_000,
            window: 1_000_000,
            soft_cap_pct: 60,
            spills: 0,
            compactions: 0,
        }));
        let rows: String = context_lines(&t, 80, ON).iter().map(text).collect();
        assert!(rows.contains("3k of 1M"), "{rows}");
        assert!(!rows.contains("1000k"), "{rows}");
        let watch = watch_row(&t.events[0]).unwrap();
        assert_eq!(watch.subject, "0% · 3k of 1M");
    }

    #[test]
    fn spend_reads_through_the_one_formatter() {
        let mut t = task(fin(Some(0)));
        t.model_calls = 2;
        t.spend_usd = 0.0012;
        // Under a cent never reads as free.
        assert_eq!(summary_fact(&t), "spend $0.0012");
        assert_eq!(crate::model::spend_text(&t), "$0.0012");
        t.spend_usd = 3.4;
        assert_eq!(summary_fact(&t), "spend $3.40");
        let row = watch_row(&ev(EventKind::ModelCall {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            provider: "anthropic".into(),
            route: None,
            model: "claude".into(),
            input_tokens: 1,
            output_tokens: 1,
            cost_usd: 0.00116,
            latency_ms: 1,
            context_files: vec![],
        }))
        .unwrap();
        assert_eq!(row.outcome, govrun_core::money::usd_text(1_160));
    }

    #[test]
    fn the_launcher_draws_one_accent_and_the_warning_colour_only() {
        // The three tones (greys) and the three state colours.
        let states = [ON.allow().fg, ON.ask().fg, ON.deny().fg];
        let allowed = |c: Option<Color>| match c {
            None => true,
            Some(Color::Rgb(r, g, b)) => {
                states.contains(&c) || (r.abs_diff(g) < 30 && g.abs_diff(b) < 30)
            }
            _ => false,
        };
        let now = std::time::Instant::now();
        let mut tasks = Vec::new();
        for engine in [
            EngineId::ClaudeCode,
            EngineId::Codex,
            EngineId::Gemini,
            EngineId::OpenCode,
            EngineId::Native,
        ] {
            let mut t = task(TaskState::Running { since: now });
            t.engine = engine;
            t.allow = 2;
            t.deny = 1;
            tasks.push(t);
        }
        let mut waiting = task(TaskState::Idle { since: now });
        waiting.waiting = Some("Proceed?".into());
        tasks.push(waiting);
        tasks.push(task(fin(Some(0))));
        tasks.push(task(fin(Some(2))));
        let mut orphan = task(fin(None));
        orphan.orphaned = true;
        tasks.push(orphan);
        let mut lines: Vec<Line<'static>> = legend_lines(40, false, ON);
        lines.extend(legend_lines(24, true, ON));
        for t in &tasks {
            lines.extend(rail_lines(t, true, 40, false, ON));
            lines.push(stage_tab(Some(t), true, None, 80, ON));
            lines.push(one_line_summary(t, 80, ON));
            lines.push(pane_foot_line(
                t,
                std::path::Path::new("/w/repo"),
                Some("main"),
                100,
                ON,
            ));
        }
        for (word, observed) in [
            ("allow", false),
            ("block", false),
            ("ask", false),
            ("none", true),
            ("allow", true),
        ] {
            lines.push(Line::from(tool_call_row("bash", word, "", observed, ON)));
        }
        for s in lines.iter().flat_map(|l| l.spans.iter()) {
            assert!(
                allowed(s.style.fg) && allowed(s.style.bg),
                "{:?} draws {:?}",
                s.content,
                s.style
            );
        }
        // The legend tells the states apart by shape.
        let legend: Vec<String> = legend_lines(80, false, ON).iter().map(text).collect();
        let glyphs: Vec<&str> = LEGEND_STATES.iter().map(|(g, _, _)| *g).collect();
        let active = glyphs[0];
        assert!(
            glyphs.iter().skip(1).all(|g| *g != active),
            "no other state shares active's glyph: {legend:?}"
        );
    }

    #[test]
    fn the_native_column_shows_real_zeros_and_the_tiles_token_text() {
        // The three cases of the harness's own meter, pinned so the
        // column and the tile cannot drift apart.
        assert_eq!(context_tokens(0, 1_000_000), "0 tokens of 1M");
        assert_eq!(context_tokens(260, 1_000_000), "260 tokens of 1M");
        assert_eq!(context_tokens(82_000, 200_000), "82k of 200k");
        assert_eq!(context_tokens(1_200_000, 2_000_000), "1.2M of 2M");
        assert_eq!(used_tokens_text(999), "999 tokens");
        assert_eq!(context_detail(260, 1_000_000), "0% · 260 tokens of 1M");
        assert!(!context_detail(0, 1_000_000).contains("0k"));
        assert_eq!(
            catalog_window(govrun_core::NATIVE_DEFAULT_MODEL),
            Some(1_000_000)
        );
        assert_eq!(catalog_window("no-such-model"), None);

        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        t.model = govrun_core::NATIVE_DEFAULT_MODEL.into();
        let col: Vec<String> = column_lines(Some(&t), false, 36, ON)
            .iter()
            .map(text)
            .collect();
        assert!(col.iter().any(|l| l == " spend $0.00"), "{col:?}");
        assert!(col.iter().any(|l| l == " 0 model calls"), "{col:?}");
        // Turn 0 in the harness's words (`0 tokens of 1M`, never `0 of
        // 1M`); at the column's width the line wraps at its separator.
        let joined = col.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" · ");
        assert!(
            joined.contains("Context ░░░░░░░░░░ 0% · 0 tokens of 1M"),
            "{col:?}"
        );
        assert!(!joined.contains("0 of 1M"), "{col:?}");
        // The state row is labelled where no tile title says it.
        assert!(col.iter().any(|l| l == " state active"), "{col:?}");
        let titled: Vec<String> = column_lines_with(Some(&t), false, 36, true, ON)
            .iter()
            .map(text)
            .collect();
        assert!(!titled.iter().any(|l| l.contains("active")), "{titled:?}");
        assert!(!col.iter().any(|l| l.contains("not reported")), "{col:?}");
        assert!(!col.iter().any(|l| l.contains("context window")), "{col:?}");
        // The narrow governance tab says the same.
        let gov: Vec<String> = governance_lines(&t, false, 100, false, ON)
            .iter()
            .map(text)
            .collect();
        assert!(gov[1].contains("$0.00 · 0 model calls"), "{}", gov[1]);
        // A model the catalog does not list: the share alone.
        t.model = "some-local-model".into();
        let col: Vec<String> = column_lines(Some(&t), false, 36, ON)
            .iter()
            .map(text)
            .collect();
        assert!(
            col.iter().any(|l| l.trim() == "Context ░░░░░░░░░░ 0%"),
            "{col:?}"
        );
        // Another engine keeps saying what it does not report.
        t.engine = EngineId::Codex;
        let col: Vec<String> = column_lines(Some(&t), false, 36, ON)
            .iter()
            .map(text)
            .collect();
        assert!(col.iter().any(|l| l.contains("not reported")), "{col:?}");
        assert!(
            col.iter().any(|l| l == " context window: not tracked"),
            "{col:?}"
        );
    }

    #[test]
    fn column_row_reads_error_from_the_finish_marker() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        let recorded = |tool: &str| EventKind::Verdict {
            tool: tool.into(),
            verdict: VerdictKind::Allow,
            rule: Some(govrun_core::RECORDED_RULE.into()),
            reason: None,
        };
        let mut o = task(run);
        o.cwd = PathBuf::from("/w/repo");
        let o = with_events(
            o,
            vec![
                // A read of a missing file: no exit code, the row carries
                // the tool's error, and the call reads `error`.
                EventKind::ToolCallStarted {
                    tool: "read".into(),
                    summary: "read main.rs".into(),
                    subject: "read · /w/repo/main.rs".into(),
                },
                recorded("read"),
                EventKind::ToolCall {
                    tool: "read".into(),
                    command: None,
                    paths: vec!["/w/repo/main.rs".into()],
                    exit_code: None,
                    bytes_returned: 0,
                    error: Some("not found: /w/repo/main.rs".into()),
                },
                // The same read that succeeded stays `recorded`.
                EventKind::ToolCallStarted {
                    tool: "read".into(),
                    summary: "read lib.rs".into(),
                    subject: "read · /w/repo/lib.rs".into(),
                },
                recorded("read"),
                EventKind::ToolCall {
                    tool: "read".into(),
                    command: None,
                    paths: vec!["/w/repo/lib.rs".into()],
                    exit_code: None,
                    bytes_returned: 9,
                    error: None,
                },
            ],
        );
        let rows: Vec<String> = column_call_rows(&o)
            .into_iter()
            .map(no_stamp)
            .flat_map(|r| column_call_lines(&r, 40, ON))
            .map(|l| text(&l))
            .collect();
        assert_eq!(
            rows,
            [" ✗ read · main.rs · error", " ● read · lib.rs · recorded"]
        );
        // An errored call is recorded, not blocked: the counts are as
        // for a succeeded one.
        assert_eq!(o.deny, 0);
        assert_eq!(o.checked(), 2);
        assert!(
            counter_phrase(&o).ends_with("0 blocked"),
            "{}",
            counter_phrase(&o)
        );
    }

    #[test]
    fn column_rows_read_like_the_transcript() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let run = TaskState::Running {
            since: std::time::Instant::now(),
        };
        let started = |tool: &str, summary: &str| EventKind::ToolCallStarted {
            tool: tool.into(),
            summary: summary.into(),
            subject: String::new(),
        };
        let done = |tool: &str, command: Option<&str>, path: Option<&str>, exit: Option<i32>| {
            EventKind::ToolCall {
                tool: tool.into(),
                command: command.map(str::to_string),
                paths: path.map(|p| vec![p.to_string()]).unwrap_or_default(),
                exit_code: exit,
                bytes_returned: 1,
                error: None,
            }
        };
        let verdict = |tool: &str, v: VerdictKind, rule: &str| EventKind::Verdict {
            tool: tool.into(),
            verdict: v,
            rule: Some(rule.into()),
            reason: None,
        };
        let recorded = |tool: &str| verdict(tool, VerdictKind::Allow, govrun_core::RECORDED_RULE);
        let row_texts = |t: &ViewTask, w: usize| -> Vec<String> {
            column_call_rows(t)
                .into_iter()
                .map(no_stamp)
                .flat_map(|r| column_call_lines(&r, w, ON))
                .map(|l| text(&l))
                .collect()
        };
        // Observed: the shell call names its command once it finished,
        // a read its path relative to the workspace.
        let mut o = task(run);
        o.cwd = PathBuf::from("/w/repo");
        let o = with_events(
            o,
            vec![
                started("bash", "bash · read"),
                recorded("bash"),
                done("bash", Some("ls"), Some("/w/repo"), Some(0)),
                started("read", "read src/main.rs"),
                recorded("read"),
                done("read", None, Some("/w/repo/src/main.rs"), None),
                started("glob", "glob * in ."),
                recorded("glob"),
                done("glob", None, Some("/w/repo"), None),
                started("bash", "bash · build"),
                recorded("bash"),
                done("bash", Some("make"), Some("/w/repo"), Some(2)),
                // A start with its subject (S2) names it before the
                // finish, and the finish's command never replaces it.
                EventKind::ToolCallStarted {
                    tool: "read".into(),
                    summary: "read · file".into(),
                    subject: "read · /w/repo/src/lib.rs".into(),
                },
                recorded("read"),
                done("read", None, Some("/w/repo/src/lib.rs"), None),
            ],
        );
        assert_eq!(
            row_texts(&o, 40),
            [
                " ● bash · ls · recorded",
                " ● read · src/main.rs · recorded",
                " ● glob · * in . · recorded",
                " ✗ bash · make · error",
                " ● read · src/lib.rs · recorded",
            ]
        );
        // Enforced: an open ask waits, a user's deny reads `you`, a rule's
        // names the rule, and nothing reads BLOCK or a bare `user`.
        let mut e = task(run);
        e.enforced = Some(true);
        let e = with_events(
            e,
            vec![
                started("bash", "bash · read"),
                verdict(
                    "bash",
                    VerdictKind::Ask,
                    "policy rule 1: review every shell command",
                ),
            ],
        );
        // The ask's rule is its reason, on the next line.
        assert_eq!(
            row_texts(&e, 40),
            [
                " ◦ bash · read · waiting for you",
                "   review every shell command"
            ]
        );
        assert_eq!(e.checked(), 0);
        // The ask's start carries the subject (S2): the row names the
        // command, never the shape, and the inbox line wraps whole.
        let mut s = task(run);
        s.enforced = Some(true);
        let s = with_events(
            s,
            vec![
                EventKind::ToolCallStarted {
                    tool: "bash".into(),
                    summary: "bash · read".into(),
                    subject: "bash · ls".into(),
                },
                verdict(
                    "bash",
                    VerdictKind::Ask,
                    "policy rule 1: review every shell command",
                ),
            ],
        );
        assert_eq!(
            row_texts(&s, 40),
            [
                " ◦ bash · ls · waiting for you",
                "   review every shell command"
            ]
        );
        assert_eq!(s.ask, 1);
        let col: Vec<String> = column_lines(Some(&s), false, 36, ON)
            .iter()
            .map(text)
            .collect();
        let inbox = col
            .iter()
            .position(|l| l.contains("Approval Inbox (1)"))
            .unwrap();
        // The first row carries the ask's `HH:MM`.
        assert_eq!(strip_stamp(&col[inbox + 1]), " bash · ls · review every");
        assert_eq!(col[inbox + 2].trim_end(), " shell command");
        assert!(col.iter().all(|l| !l.ends_with('…')), "{col:?}");
        // The turn stopped before an answer: the gate closes the ask
        // (`AskResolved`, then a deny with `reason: interrupted` and no
        // rule), so the row reads `not run · interrupted`, nothing waits
        // and nothing is blocked.
        let s = with_events(
            s,
            vec![
                EventKind::AskResolved {
                    ask_id: "call-1".into(),
                    answer: govrun_core::INTERRUPTED_REASON.into(),
                    via: None,
                },
                EventKind::Verdict {
                    tool: "bash".into(),
                    verdict: VerdictKind::Deny,
                    rule: None,
                    reason: Some(govrun_core::INTERRUPTED_REASON.into()),
                },
            ],
        );
        assert_eq!(row_texts(&s, 40), [" ◦ bash · ls · not run · interrupted"]);
        assert_eq!((s.deny, s.ask), (0, 0));
        assert_eq!(counter_phrase(&s), "1 checked · 0 blocked");
        let col: Vec<String> = column_lines(Some(&s), false, 36, ON)
            .iter()
            .map(text)
            .collect();
        assert!(
            col.iter()
                .any(|l| l.contains("Approval Inbox (0 · 1 answered)")),
            "{col:?}"
        );
        assert!(!col.iter().any(|l| l.contains('✗')), "{col:?}");
        let e = with_events(
            e,
            vec![
                verdict("bash", VerdictKind::Deny, "user"),
                started("bash", "bash · remove"),
                verdict("bash", VerdictKind::Deny, "policy rule 2"),
                started("read", "read main.rs"),
                verdict("read", VerdictKind::Allow, "policy rule 3"),
                done("read", None, Some("/w/main.rs"), None),
            ],
        );
        assert_eq!(
            row_texts(&e, 60),
            // A block's reason goes on the next line, one sentence.
            [
                " ✗ bash · read · blocked",
                "   blocked by you",
                " ✗ bash · remove · blocked",
                "   policy rule 2",
                " ● read · main.rs · allowed · policy rule 3",
            ]
        );
        assert_eq!(e.checked(), 3);
        let all = row_texts(&e, 60).join("\n");
        assert!(!all.contains("Block") && !all.contains("user"), "{all}");
        // Narrow: the reason goes under the word, the target stays (cut
        // from the left when long), and no row ends in `…`.
        let rows = row_texts(&e, 24);
        assert!(
            rows.contains(&" ✗ bash · read · blocked".to_string()),
            "{rows:?}"
        );
        assert!(rows.contains(&"   blocked by you".to_string()), "{rows:?}");
        assert!(
            rows.contains(&" ✗ bash · …ove · blocked".to_string()),
            "{rows:?}"
        );
        assert!(rows.contains(&"   policy rule 2".to_string()), "{rows:?}");
        assert!(rows.iter().all(|r| !r.ends_with('…')), "{rows:?}");
        assert!(rows.iter().all(|r| r.width() <= 24), "{rows:?}");
        assert_eq!(fit_left("/very/long/path/to/main.rs", 10), "…o/main.rs");
        assert_eq!(fit_left("ls", 10), "ls");
        assert_eq!(
            relative_target("/w/repo/src/a.rs", std::path::Path::new("/w/repo")),
            "src/a.rs"
        );
        assert_eq!(
            relative_target("/w/repo", std::path::Path::new("/w/repo")),
            "."
        );
        assert_eq!(
            relative_target("ls -la", std::path::Path::new("/w/repo")),
            "ls -la"
        );
    }

    #[test]
    fn a_windows_workspace_folds_with_either_separator() {
        assert_eq!(
            fold_either_separator("C:/w/repo/src/a.rs", r"C:\w\repo"),
            "src/a.rs"
        );
        assert_eq!(
            fold_either_separator(r"C:\w\repo\src\a.rs", "C:/w/repo"),
            r"src\a.rs"
        );
        assert_eq!(fold_either_separator(r"C:\w\repo/src", r"C:\w\repo"), "src");
        assert_eq!(fold_either_separator("C:/w/repo", r"C:\w\repo"), ".");
        assert_eq!(
            fold_either_separator(r"C:\w\repository\a", r"C:\w\repo"),
            r"C:\w\repository\a"
        );
        assert_eq!(fold_either_separator("ls -la", r"C:\w\repo"), "ls -la");
    }

    #[test]
    fn a_call_review_held_reads_held_not_errored() {
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        t.enforced = Some(true);
        t.cwd = PathBuf::from("/w");
        for kind in [
            EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "bash · push".into(),
                subject: "bash · git push --force".into(),
            },
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Allow,
                rule: None,
                reason: None,
            },
            EventKind::ToolCall {
                tool: "bash".into(),
                command: Some("git push --force".into()),
                paths: vec![],
                exit_code: None,
                bytes_returned: 0,
                error: Some(govrun_core::HELD_REVIEW.into()),
            },
        ] {
            t.events.push(ev(kind));
        }
        let rows = column_call_rows(&t);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].word, govrun_core::HELD_REVIEW);
    }

    #[test]
    fn an_interrupted_row_keeps_its_command_at_the_columns_widths() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        t.enforced = Some(true);
        t.cwd = PathBuf::from("/w");
        for kind in [
            EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "bash · read".into(),
                subject: "bash · ls".into(),
            },
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Ask,
                rule: Some("policy rule 1: every shell call".into()),
                reason: None,
            },
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Deny,
                rule: None,
                reason: Some(govrun_core::INTERRUPTED_REASON.into()),
            },
        ] {
            t.events.push(ev(kind));
        }
        let rows = column_call_rows(&t);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            (rows[0].target.as_str(), rows[0].word.as_str()),
            ("ls", "not run · interrupted")
        );
        // The wide column: one row, the command and the whole word (the
        // row's `HH:MM` left out here; its own test covers it).
        let row = no_stamp(rows[0].clone());
        let wide: Vec<String> = column_call_lines(&row, 36, ON).iter().map(text).collect();
        assert_eq!(wide, [" ◦ bash · ls · not run · interrupted"]);
        // The narrow column: the command stays, the reason goes under.
        let narrow: Vec<String> = column_call_lines(&row, 32, ON).iter().map(text).collect();
        assert_eq!(narrow, [" ◦ bash · ls · not run", "   interrupted"]);
        for w in 24..=48 {
            let lines: Vec<String> = column_call_lines(&rows[0], w, ON)
                .iter()
                .map(text)
                .collect();
            assert!(lines[0].contains("bash · ls"), "{w}: {lines:?}");
            assert!(lines.iter().all(|l| l.width() <= w), "{w}: {lines:?}");
        }
        // Counted as checked, never as blocked: the same words on the
        // status line, in the column and on the exit line.
        assert_eq!(counter_phrase(&t), "1 checked · 0 blocked");
        assert_eq!(crate::app::audit_counts(&t), "1 checked · 0 blocked");
    }

    #[test]
    fn the_column_reads_the_interrupted_estimate_with_a_tilde() {
        assert_eq!(context_tokens(0, 1_000_000), "0 tokens of 1M");
        assert_eq!(context_estimate(4_000, 1_000_000), "~4k of 1M");
        assert_eq!(context_estimate(744, 1_000_000), "~744 tokens of 1M");
        let rows = |t: &ViewTask| -> String {
            context_lines(t, 80, ON)
                .iter()
                .map(text)
                .map(|r| r.trim().to_string())
                .collect::<Vec<_>>()
                .join(" · ")
        };
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        t.model = govrun_core::NATIVE_DEFAULT_MODEL.into();
        // Turn 0: the real zero, in the harness's words.
        assert_eq!(rows(&t), "Context ░░░░░░░░░░ 0% · 0 tokens of 1M");
        assert_eq!(interrupted_estimate(&t), None);
        // A turn stopped before its first reading: the estimate, with
        // the window from the catalog.
        t.events.push(ev(EventKind::Interrupted {
            turn: 1,
            tokens_sent_estimate: 4_000,
        }));
        assert_eq!(rows(&t), "Context ░░░░░░░░░░ 0% · ~4k of 1M");
        assert_eq!(interrupted_estimate(&t), Some(4_000));
        // A reading after it: the reading wins, no `~`.
        t.events.push(ev(EventKind::ContextUsage {
            used: 120,
            window: 1_000_000,
            soft_cap_pct: 60,
            spills: 0,
            compactions: 0,
        }));
        assert_eq!(interrupted_estimate(&t), None);
        let r = rows(&t);
        assert!(r.contains("120 tokens of 1M") && !r.contains('~'), "{r}");
        // A stop after the reading: the estimate again, with the
        // reading's cap and spills.
        t.events.push(ev(EventKind::Interrupted {
            turn: 2,
            tokens_sent_estimate: 744,
        }));
        assert_eq!(
            rows(&t),
            "Context ░░░░░░░░░░ 0% · ~744 tokens of 1M · compacts at 60% · 0 spilled"
        );
        // A model the catalog does not list: the estimate alone.
        let mut u = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        u.engine = EngineId::Native;
        u.model = "some-local-model".into();
        u.events.push(ev(EventKind::Interrupted {
            turn: 1,
            tokens_sent_estimate: 4_000,
        }));
        assert_eq!(rows(&u), "Context ░░░░░░░░░░ 0% · ~4k sent");
    }

    #[test]
    fn rail_words_quit_hint_help_rows_and_muted_tile_hints() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        // The quit confirmation: no semicolon, no "stop".
        let (mut app, a, _) = two_pane_app();
        app.quit_armed = Some(1);
        let foot = text(&footer_line(&app, 120));
        assert_eq!(foot.trim(), "1 agent running · q again quits");
        app.quit_armed = Some(2);
        assert_eq!(
            text(&footer_line(&app, 120)).trim(),
            "2 agents running · q again quits"
        );
        app.quit_armed = None;
        // `s` and `x` explained in one row each in the `?` overlay.
        let help: Vec<String> = help_lines(usize::from(help_box_width(80) - 2), false, ON)
            .iter()
            .map(text)
            .collect();
        for key in ["s", "x"] {
            let at = help
                .iter()
                .position(|r| r.starts_with(&format!("    {key:<12}")))
                .unwrap();
            assert!(
                !help[at + 1].starts_with(&" ".repeat(HELP_KEY_COLS)),
                "{key} wraps: {help:?}"
            );
        }
        // The tile's footer hints (the harness's last row) dim while the
        // rail has the keys, and not while typing into the tile.
        native_lone_tile(&mut app, a);
        let parser = vt100::Parser::new(20, 60, 0);
        let screen = std::sync::Arc::new(std::sync::Mutex::new(parser));
        screen
            .lock()
            .unwrap()
            .process(b"\x1b[1;1Hwelcome\x1b[99;1Hq quit hints");
        for t in &mut app.tasks {
            if t.id == a {
                t.screen = Some(screen.clone());
            }
        }
        let hint_style = |app: &mut App| {
            let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
            term.draw(|f| draw(f, app)).unwrap();
            let buf = term.backend().buffer().clone();
            let (x, y) = (0..40u16)
                .find_map(|y| {
                    let row: String = (0..120u16).map(|x| buf[(x, y)].symbol()).collect();
                    row.find("q quit hints")
                        .map(|i| (row[..i].chars().count() as u16, y))
                })
                .expect("the hints row");
            (buf[(x, y)].fg, buf[(x, y)].modifier)
        };
        // Muted by colour, never the dim attribute. The palette is pinned to
        // true colour: a runner without COLORTERM would detect 256 colours.
        app.palette = ON;
        app.typing = false;
        let (fg, m) = hint_style(&mut app);
        assert_eq!(Some(fg), ON.muted().fg);
        assert!(!m.contains(Modifier::DIM));
        app.typing = true;
        assert_ne!(Some(hint_style(&mut app).0), ON.muted().fg);
    }

    #[test]
    fn the_column_inbox_keeps_answered_asks_like_the_drawer() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        let rows = |t: &ViewTask, connected: bool| -> Vec<String> {
            column_lines(Some(t), connected, 60, ON)
                .iter()
                .map(text)
                .map(|r| strip_stamp(r.trim()))
                .collect()
        };
        // Each section opens on its labelled rule.
        let at = |rows: &[String]| {
            rows.iter()
                .position(|r| r.starts_with("─ Approval Inbox"))
                .unwrap()
        };
        // Nothing ever asked, standalone: one `no approvals waiting` line
        // and, once at the column's foot, the hint.
        let r = rows(&t, false);
        assert!(
            r.iter().any(|l| l.starts_with("─ Approval Inbox (0) ─")),
            "{r:?}"
        );
        assert_eq!(r.iter().filter(|l| *l == "no approvals waiting").count(), 1);
        assert_eq!(
            r.last().map(String::as_str),
            Some("standalone: run the SecureVector app for rules")
        );
        let r = rows(&t, true);
        assert!(!r.iter().any(|l| l.contains("standalone")), "{r:?}");
        assert!(r.iter().any(|l| l == "no approvals waiting"), "{r:?}");
        let own = |t: &ViewTask, kind| Event {
            task_id: t.id,
            ..ev(kind)
        };
        for kind in [
            EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "bash · ls".into(),
                subject: "bash · ls".into(),
            },
            EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Ask,
                rule: Some("policy rule 1: every shell call".into()),
                reason: None,
            },
        ] {
            let e = own(&t, kind);
            t.apply(e);
        }
        // Waiting: the command, the rule's words; the app named only when
        // it is connected.
        let r = rows(&t, false);
        let i = at(&r);
        assert!(r[i].starts_with("─ Approval Inbox (1) ─"), "{r:?}");
        assert_eq!(r[i + 1], "bash · ls · every shell call");
        assert_eq!(r[i + 2], "answer y/n in the tile");
        let r = rows(&t, true);
        assert_eq!(
            r[at(&r) + 2],
            "answer y/n in the tile or approve in the SecureVector app"
        );
        // Answered (denied): the heading keeps it, the line under it.
        let e = own(
            &t,
            EventKind::AskResolved {
                ask_id: "c1".into(),
                answer: "deny".into(),
                via: None,
            },
        );
        t.apply(e);
        for connected in [false, true] {
            let r = rows(&t, connected);
            let i = at(&r);
            assert!(
                r[i].starts_with("─ Approval Inbox (0 · 1 answered) ─"),
                "{r:?}"
            );
            assert_eq!(r[i + 1], "bash · ls · asked → blocked · you", "{r:?}");
            assert!(!r.iter().any(|l| l.starts_with("standalone")), "{r:?}");
        }
        let mut a = inbox_asks(&t)[0].clone();
        a.answer = Some("allow".into());
        assert_eq!(a.answered_line(), "bash · ls · asked → allowed by you");
        a.answer = Some(govrun_core::INTERRUPTED_REASON.into());
        assert_eq!(
            a.answered_line(),
            "bash · ls · asked → not run · interrupted"
        );
    }

    #[test]
    fn the_in_flight_estimate_clears_on_the_calls_end_and_on_an_empty_start() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        // A stop, then a new call with no estimate: nothing newer than a
        // reading, so the old stop's `~` does not come back.
        t.events.push(ev(EventKind::Interrupted {
            turn: 1,
            tokens_sent_estimate: 4_000,
        }));
        t.events
            .push(ev(EventKind::ModelCallStarted { tokens_estimate: 0 }));
        assert_eq!(interrupted_estimate(&t), None);
        // A call in flight, then its `model_call`: measured, no `~`.
        t.events.push(ev(EventKind::ModelCallStarted {
            tokens_estimate: 900,
        }));
        assert_eq!(interrupted_estimate(&t), Some(900));
        t.events.push(ev(EventKind::ModelCall {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            provider: "anthropic".into(),
            route: None,
            model: "claude".into(),
            input_tokens: 950,
            output_tokens: 10,
            cost_usd: 0.001,
            latency_ms: 5,
            context_files: vec![],
        }));
        assert_eq!(interrupted_estimate(&t), None);
        // A call that fails: the harness writes a context row, which clears it.
        t.events.push(ev(EventKind::ModelCallStarted {
            tokens_estimate: 1_200,
        }));
        t.events.push(ev(EventKind::ContextUsage {
            used: 950,
            window: 1_000_000,
            soft_cap_pct: 60,
            spills: 0,
            compactions: 0,
        }));
        assert_eq!(interrupted_estimate(&t), None);
    }

    #[test]
    fn an_answer_pairs_with_its_own_ask_by_id() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        let ask = |tool: &str, id: &str| {
            vec![
                EventKind::ToolCallStarted {
                    tool: tool.into(),
                    summary: format!("{tool} · {id}"),
                    subject: String::new(),
                },
                EventKind::Verdict {
                    tool: tool.into(),
                    verdict: VerdictKind::Ask,
                    rule: Some("policy rule 1: every call".into()),
                    reason: None,
                },
                EventKind::Ask {
                    tool: tool.into(),
                    ask_id: id.into(),
                    justification: String::new(),
                },
            ]
        };
        for k in ask("bash", "a1").into_iter().chain(ask("read", "a2")) {
            t.events.push(ev(k));
        }
        // The newer ask is answered first.
        t.events.push(ev(EventKind::AskResolved {
            ask_id: "a2".into(),
            answer: "allow".into(),
            via: None,
        }));
        let asks = inbox_asks(&t);
        assert_eq!(asks[0].answer, None);
        assert_eq!(asks[1].answer.as_deref(), Some("allow"));
        assert_eq!(
            asks[1].answered_line(),
            "read · a2 · asked → allowed by you"
        );
        // A record without `ask` rows falls back to the oldest open one.
        let mut u = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        for k in ask("bash", "b1") {
            if !matches!(k, EventKind::Ask { .. }) {
                u.events.push(ev(k));
            }
        }
        u.events.push(ev(EventKind::AskResolved {
            ask_id: "b1".into(),
            answer: "deny".into(),
            via: None,
        }));
        assert_eq!(inbox_asks(&u)[0].answer.as_deref(), Some("deny"));
    }

    #[test]
    fn calls_scored_by_the_decision_model_carry_the_d_tag() {
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        for (tool, id, scored) in [("bash", "a1", true), ("read", "a2", false)] {
            for k in [
                EventKind::ToolCallStarted {
                    tool: tool.into(),
                    summary: format!("{tool} · {id}"),
                    subject: String::new(),
                },
                EventKind::Verdict {
                    tool: tool.into(),
                    verdict: VerdictKind::Ask,
                    rule: Some("policy rule 1: every call".into()),
                    reason: None,
                },
                EventKind::Ask {
                    tool: tool.into(),
                    ask_id: id.into(),
                    justification: String::new(),
                },
            ] {
                t.events.push(ev(k));
            }
            if scored {
                t.events.push(ev(EventKind::Decision {
                    model: "jev-latest".into(),
                    route: "typesafe systemone".into(),
                    question_ids: vec!["risk".into()],
                    answers: vec![govrun_core::AuditAnswer {
                        id: "risk".into(),
                        kind: "score".into(),
                        value: "low (1.00)".into(),
                        confidence: Some(0.94),
                    }],
                    input_tokens: 0,
                    output_tokens: 0,
                    cost_usd: 0.0,
                    cost_unknown: false,
                    latency_ms: 5,
                    purpose: format!("ask:{id}"),
                }));
            }
        }
        // A `/decide` question is no call: it tags nothing.
        t.events.push(ev(EventKind::Decision {
            model: "jev-latest".into(),
            route: "typesafe systemone".into(),
            question_ids: vec![],
            answers: vec![],
            input_tokens: 0,
            output_tokens: 0,
            cost_usd: 0.0,
            cost_unknown: false,
            latency_ms: 5,
            purpose: "user".into(),
        }));
        let rows = column_call_rows(&t);
        assert_eq!(
            rows.iter().map(|r| r.scored).collect::<Vec<_>>(),
            [true, false]
        );
        let tagged = text(&column_call_lines(&rows[0], 60, ON)[0]);
        assert!(tagged.contains("waiting for you d"), "{tagged}");
        assert!(!text(&column_call_lines(&rows[1], 60, ON)[0]).contains(" d"));
        // No colour: the tag reads `[d]`.
        let plain = Palette::new(Depth::None);
        let tagged = text(&column_call_lines(&rows[0], 60, plain)[0]);
        assert!(tagged.contains("waiting for you [d]"), "{tagged}");
        let inbox = inbox_asks(&t);
        assert!(inbox[0].decision.is_some() && inbox[1].decision.is_none());
    }

    #[test]
    fn the_column_reads_the_in_flight_estimate_like_the_tile() {
        let rows = |t: &ViewTask| -> String {
            context_lines(t, 80, ON)
                .iter()
                .map(text)
                .map(|r| r.trim().to_string())
                .collect::<Vec<_>>()
                .join(" · ")
        };
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        t.model = govrun_core::NATIVE_DEFAULT_MODEL.into();
        // A call in flight before any reading: the request's estimate.
        t.events.push(ev(EventKind::ModelCallStarted {
            tokens_estimate: 722,
        }));
        assert_eq!(rows(&t), "Context ░░░░░░░░░░ 0% · ~722 tokens of 1M");
        // The call measured: the reading, without `~`.
        t.events.push(ev(EventKind::ContextUsage {
            used: 812,
            window: 1_000_000,
            soft_cap_pct: 60,
            spills: 0,
            compactions: 0,
        }));
        let r = rows(&t);
        assert!(r.contains("812 tokens of 1M") && !r.contains('~'), "{r}");
        // The next call in flight: its estimate over the reading.
        t.events.push(ev(EventKind::ModelCallStarted {
            tokens_estimate: 4_120,
        }));
        assert_eq!(interrupted_estimate(&t), Some(4_120));
        assert!(rows(&t).contains("~4k of 1M"), "{}", rows(&t));
        // Stopped mid-call: the `interrupted` event's estimate.
        t.events.push(ev(EventKind::Interrupted {
            turn: 2,
            tokens_sent_estimate: 4_300,
        }));
        assert_eq!(interrupted_estimate(&t), Some(4_300));
        // An older started row without an estimate says nothing.
        let mut u = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        u.engine = EngineId::Native;
        u.model = govrun_core::NATIVE_DEFAULT_MODEL.into();
        u.events
            .push(ev(EventKind::ModelCallStarted { tokens_estimate: 0 }));
        assert_eq!(rows(&u), "Context ░░░░░░░░░░ 0% · 0 tokens of 1M");
    }

    #[test]
    fn the_strip_highlights_the_focused_chip_while_the_rail_has_the_keys() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        let a = t.id;
        app.tasks.push(t);
        native_lone_tile(&mut app, a);
        let selected = |app: &App| {
            tab_strip(app, 120, ON)
                .0
                .spans
                .iter()
                .any(|s| s.style.bg == ON.selected_card().bg && !s.content.contains("new"))
        };
        // The rail (the strip) has the keys: the chip is highlighted.
        app.typing = false;
        assert!(selected(&app));
        // Typing into the agent: the underline alone marks it.
        app.typing = true;
        assert!(!selected(&app));
        assert!(ON.selected_card().bg.is_some());
    }

    #[test]
    fn with_the_other_engines_off_the_form_has_no_engine_row_and_covers_the_tile() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut ctx = crate::test_support::context();
        ctx.other_engines = false;
        ctx.opened = crate::Opened::Harness;
        let mut app = App::new(ctx, (20, 60));
        for (w, h) in [(100u16, 30u16), (140, 44)] {
            app.set_terminal_size(w, h);
            let mut t = task(TaskState::Running {
                since: std::time::Instant::now(),
            });
            t.engine = EngineId::Native;
            t.name = "fix login".into();
            // A live tile full of text the form must cover.
            let parser = vt100::Parser::new(20, 60, 0);
            let screen = std::sync::Arc::new(std::sync::Mutex::new(parser));
            {
                let mut p = screen.lock().unwrap();
                for _ in 0..18 {
                    p.process(
                        b"\xe2\x95\xad\xe2\x94\x80 tile text \xe2\x94\x82 more \xe2\x95\xae\r\n",
                    );
                }
            }
            t.screen = Some(screen);
            let id = t.id;
            app.tasks = vec![t];
            app.tiles = vec![Some(id)];
            app.selected = Some(id);
            app.open_form();
            assert_eq!(app.form.as_ref().unwrap().field, 1, "opens on the model");
            let rows = screen_rows(&mut app, w, h);
            let all = rows.join("\n");
            for word in ["OpenCode", "engine", "←/→ engine"] {
                assert!(!all.contains(word), "{word} at {w}x{h}: {all}");
            }
            assert!(all.contains("e.g. claude-sonnet-5, gpt-"), "{all}");
            // The tile's own glyphs never show through under the form.
            assert!(!all.contains("tile text"), "{all}");
            let top = rows.iter().position(|r| r.contains("new agent")).unwrap();
            let bottom = rows[top..]
                .iter()
                .position(|r| r.contains('╰'))
                .map(|i| top + i)
                .unwrap();
            for r in &rows[top + 1..bottom] {
                assert!(!r.contains("more"), "{r:?}");
            }
            // The footer lists the form's keys without the engine arrows.
            assert!(
                rows[h as usize - 1].contains("Enter launch"),
                "{}",
                rows[h as usize - 1]
            );
            assert!(
                !rows[h as usize - 1].contains("engine"),
                "{}",
                rows[h as usize - 1]
            );
            app.form = None;
        }
        assert_eq!(
            model_placeholder(true),
            "e.g. claude, gpt-5.5, opencode/big-pickle"
        );
        let off = model_placeholder(false);
        assert!(off.starts_with("e.g. claude-sonnet-5, gpt-"), "{off}");
        assert!(!off.contains("opencode"), "{off}");
    }

    #[test]
    fn the_header_counts_this_views_agents_only() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        // A live agent of another window under the same HOME: on the
        // rail, not counted.
        let mut other = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        other.owned = None;
        app.tasks.push(other);
        // Earlier sessions under the same HOME: history, never counted.
        for _ in 0..7 {
            app.tasks.push(task(fin(Some(0))));
        }
        let mut elsewhere = task(TaskState::Elsewhere);
        elsewhere.last_write = Some(std::time::SystemTime::now());
        app.tasks.push(elsewhere);
        let order = app.order();
        let c = Counts::of(&app, &order);
        assert_eq!((c.running, c.done), (0, 0));
        assert_eq!(counts_text(c), "0 running · 0 done");
        assert_eq!(
            counts_text(Counts {
                running: 2,
                done: 0,
                waiting: 0,
            }),
            "2 running · 0 done"
        );
    }

    // Task 35, the launcher set: the column is alive, any agent gets the
    // same view, and the rhythm and width tiers hold.

    /// An event on task `id` at `at`.
    fn ev_at(id: Uuid, at: chrono::DateTime<Utc>, kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: id,
            at,
            kind,
        }
    }

    /// One shell call on task `id`: its start at `t0` with `verdict` by
    /// `rule`, and (unless blocked) its finish `ms` later.
    fn shell_call(
        id: Uuid,
        t0: chrono::DateTime<Utc>,
        ms: i64,
        cmd: &str,
        verdict: VerdictKind,
        rule: &str,
    ) -> Vec<Event> {
        let blocked = verdict == VerdictKind::Deny;
        let mut v = vec![
            ev_at(
                id,
                t0,
                EventKind::ToolCallStarted {
                    tool: "bash".into(),
                    summary: "bash · run".into(),
                    subject: format!("bash · {cmd}"),
                },
            ),
            ev_at(
                id,
                t0,
                EventKind::Verdict {
                    tool: "bash".into(),
                    verdict,
                    rule: Some(rule.into()),
                    reason: None,
                },
            ),
        ];
        if !blocked {
            v.push(ev_at(
                id,
                t0 + chrono::Duration::milliseconds(ms),
                EventKind::ToolCall {
                    tool: "bash".into(),
                    command: Some(cmd.into()),
                    paths: vec![],
                    exit_code: Some(0),
                    bytes_returned: 1,
                    error: None,
                },
            ));
        }
        v
    }

    /// A GovRun-mode key.
    fn key_ev(code: crossterm::event::KeyCode) -> crossterm::event::Event {
        crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
            code,
            crossterm::event::KeyModifiers::NONE,
        ))
    }

    /// Moves the app clock to tick `n` (12 a second), deterministically.
    fn to_tick(app: &mut App, n: u32) -> bool {
        app.advance_wait_tick(std::time::Duration::from_millis(u64::from(n) * 83 + 1))
    }

    #[test]
    fn a_new_column_row_arrives_in_its_own_colour_without_a_pulse() {
        let (mut app, a, _) = two_pane_app();
        let t0 = Utc::now();
        for e in shell_call(
            a,
            t0,
            300,
            "ls",
            VerdictKind::Allow,
            govrun_core::RECORDED_RULE,
        ) {
            app.tasks[0].apply(e);
        }
        to_tick(&mut app, 1);
        assert_eq!(
            app.column_marks(a).arriving_from,
            None,
            "an agent's history never flashes"
        );
        for e in shell_call(
            a,
            t0,
            2100,
            "cargo test",
            VerdictKind::Allow,
            govrun_core::RECORDED_RULE,
        ) {
            app.tasks[0].apply(e);
        }
        let draw = |app: &App| -> Vec<Line<'static>> {
            column_lines_marked(
                Some(&app.tasks[0]),
                false,
                36,
                true,
                app.wait(),
                app.column_marks(a),
                ON,
            )
        };
        let fg = |app: &App| -> Option<Color> {
            let lines = draw(app);
            let at = lines
                .iter()
                .position(|l| text(l).contains("Tool Calls"))
                .unwrap();
            let row = &lines[at + 2];
            row.spans
                .iter()
                .find(|s| s.content.contains("recorded"))
                .and_then(|s| s.style.fg)
        };
        // No colour pulse. The new row is drawn at once in the
        // colour it keeps.
        assert!(to_tick(&mut app, 2), "an arrival is drawn");
        assert_eq!(app.column_marks(a).arriving_from, Some(1));
        assert!(
            draw(&app)
                .iter()
                .any(|l| text(l).contains("Tool Calls (2)"))
        );
        let settled = ON.muted().fg;
        for n in 2..=7 {
            to_tick(&mut app, n);
            assert_eq!(fg(&app), settled, "tick {n}: the same colour throughout");
        }
        assert_eq!(app.column_marks(a).arriving_from, None);
        // Then nothing moves.
        assert!(!to_tick(&mut app, 8));
        assert!(!to_tick(&mut app, 30));
    }

    #[test]
    fn a_finished_call_row_says_how_long_it_took() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        let t0 = Utc::now();
        for e in shell_call(
            t.id,
            t0,
            2100,
            "cargo test",
            VerdictKind::Allow,
            govrun_core::RECORDED_RULE,
        ) {
            t.apply(e);
        }
        let rows = |w: usize| -> Vec<String> {
            column_call_rows(&t)
                .into_iter()
                .map(no_stamp)
                .flat_map(|r| column_call_lines(&r, w, ON))
                .map(|l| text(&l))
                .collect()
        };
        // The duration right-aligned on the row.
        let wide = rows(44);
        assert!(
            wide[0].starts_with(" ● bash · cargo test · recorded  "),
            "{wide:?}"
        );
        assert!(
            wide[0].ends_with("  2.1 s") && wide[0].width() == 44,
            "{wide:?}"
        );
        // The column's own widths (inside its frame) keep the duration
        // while the target still shows, cut from the left; narrower, the
        // target stays and the duration goes. Never a row ending in `…`.
        let mid = rows(34);
        assert!(
            mid[0].contains("· …") && mid[0].ends_with("2.1 s"),
            "{mid:?}"
        );
        assert_eq!(rows(30), [" ● bash · …rgo test · recorded"]);
        for w in [30, 32, 34, 36] {
            let r = rows(w);
            assert!(r[0].contains("est ·"), "the target's end shows, {w}: {r:?}");
            assert!(
                r.iter().all(|l| l.width() <= w && !l.ends_with('…')),
                "{r:?}"
            );
        }
        assert_eq!(call_took_text(chrono::Duration::milliseconds(400)), "0.4 s");
        assert_eq!(
            call_took_text(chrono::Duration::milliseconds(12_400)),
            "12 s"
        );
        assert_eq!(
            call_took_text(chrono::Duration::milliseconds(90_000)),
            "1.5 min"
        );
        // A long call still in flight: the waiting indicator counts up.
        let wait = Wait {
            now: t0 + chrono::Duration::seconds(12),
            ..Wait::still(ON)
        };
        let r = CallRow {
            glyph: GLYPH_WAITING,
            tool: "bash".into(),
            target: "cargo test".into(),
            word: "running".into(),
            tone: Tone::Neutral,
            took: govrun_tui::elapsed_text(wait.elapsed(t0)),
            keys: false,
            at: String::new(),
            scored: false,
            image: false,
        };
        let row = text(&column_call_lines(&r, 36, ON)[0]);
        assert!(row.starts_with(" ◦ bash · cargo test · running"), "{row}");
        assert!(row.trim_end().ends_with("12 s"), "{row}");
    }

    #[test]
    fn the_ask_keys_on_a_column_row_answer_the_ask() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (mut app, a, b) = two_pane_app();
        native_lone_tile(&mut app, a);
        app.tasks[0].enforced = Some(true);
        let t0 = Utc::now();
        for e in shell_call(
            a,
            t0,
            0,
            "rm -rf target",
            VerdictKind::Ask,
            "review every shell command",
        )
        .into_iter()
        .take(2)
        {
            app.tasks[0].apply(e);
        }
        let rows = column_call_rows(&app.tasks[0]);
        assert!(rows[0].keys);
        let lines: Vec<String> = column_call_lines(&no_stamp(rows[0].clone()), 36, ON)
            .iter()
            .map(text)
            .collect();
        // The row, its rule's sentence under it, its keys under that.
        assert!(lines[0].starts_with(" ◦ bash · "), "{lines:?}");
        assert!(lines[0].ends_with(" · waiting for you"), "{lines:?}");
        assert!(
            lines.iter().any(|l| l == "   review every shell command"),
            "{lines:?}"
        );
        assert_eq!(lines.last().unwrap(), &format!("   {ASK_KEYS}"));
        // `Tab` gives the column the keys, on the open ask; `y` answers it
        // as the strip's `y` does: the same key reaches the harness.
        screen_rows(&mut app, 180, 45);
        app.on_event(key_ev(crossterm::event::KeyCode::Tab));
        assert_eq!(app.column_focus(), Some(0));
        let marked = column_lines_marked(
            Some(&app.tasks[0]),
            false,
            36,
            true,
            app.wait(),
            app.column_marks(a),
            ON,
        );
        assert!(
            marked.iter().any(|l| text(l).starts_with(SELECTED_MARKER)),
            "the focused row carries the marker"
        );
        app.on_event(key_ev(crossterm::event::KeyCode::Char('y')));
        assert_eq!(app.sent, vec![b"y".to_vec()]);
        app.on_event(key_ev(crossterm::event::KeyCode::Char('a')));
        assert_eq!(app.sent.last().unwrap(), b"a");
        // `n` answers too, and does not open the new-agent form.
        app.on_event(key_ev(crossterm::event::KeyCode::Char('n')));
        assert_eq!(app.sent.last().unwrap(), b"n");
        assert!(app.form.is_none());
        // Esc hands the keys back; `n` is the new-agent key again.
        app.on_event(key_ev(crossterm::event::KeyCode::Esc));
        assert_eq!(app.column_row, None);
        app.sent.clear();
        app.on_event(key_ev(crossterm::event::KeyCode::Char('n')));
        assert!(app.sent.is_empty());
        assert!(app.form.is_some());
        let _ = b;
    }

    /// The same scripted session on `engine`: the TOOL CALLS section of
    /// its column.
    fn scripted_call_rows(engine: EngineId, enforced: Option<bool>) -> Vec<String> {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = engine;
        t.enforced = enforced;
        let id = t.id;
        let t0 = Utc::now();
        let mut events = Vec::new();
        let (allow, deny) = if enforced == Some(true) {
            (VerdictKind::Allow, VerdictKind::Deny)
        } else {
            (VerdictKind::Allow, VerdictKind::Allow)
        };
        let rule = |r: &str| {
            if enforced == Some(true) {
                r.to_string()
            } else {
                govrun_core::RECORDED_RULE.to_string()
            }
        };
        events.extend(shell_call(id, t0, 400, "ls", allow, &rule("policy rule 3")));
        events.extend(shell_call(
            id,
            t0,
            2100,
            "cargo test",
            allow,
            &rule("policy rule 3"),
        ));
        if enforced == Some(true) {
            events.extend(shell_call(id, t0, 0, "rm -rf /", deny, "no removes"));
        }
        for e in events {
            t.apply(e);
        }
        let col: Vec<String> = column_lines_at(Some(&t), true, 36, true, Wait::still(ON), ON)
            .iter()
            .map(text)
            .collect();
        let from = col.iter().position(|l| l.contains("Tool Calls")).unwrap();
        col[from..]
            .iter()
            .take_while(|l| !l.trim().is_empty())
            .cloned()
            .collect()
    }

    #[test]
    fn a_stand_in_engine_gets_the_same_column_rows_as_the_native_harness() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        // Enforced: the hooks relay's verdicts give the same rows as the
        // native harness's gate.
        let native = scripted_call_rows(EngineId::Native, Some(true));
        assert!(native.len() >= 4, "{native:?}");
        for engine in [EngineId::ClaudeCode, EngineId::Codex] {
            assert_eq!(scripted_call_rows(engine, Some(true)), native, "{engine:?}");
        }
        // Observed: the observer's rows read `recorded`, the same for all.
        let native = scripted_call_rows(EngineId::Native, None);
        for engine in [EngineId::ClaudeCode, EngineId::Codex] {
            assert_eq!(scripted_call_rows(engine, None), native, "{engine:?}");
        }
        // Where an engine gives no verdict at all, the row reads
        // `recorded`.
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Codex;
        let t0 = Utc::now();
        let mut events = shell_call(t.id, t0, 1200, "ls", VerdictKind::Allow, "x");
        events.remove(1);
        for e in events {
            t.apply(e);
        }
        let rows: Vec<String> = column_call_rows(&t)
            .into_iter()
            .map(no_stamp)
            .flat_map(|r| column_call_lines(&r, 36, ON))
            .map(|l| text(&l))
            .collect();
        assert_eq!(rows, [" ● bash · ls · recorded        1.2 s"]);
    }

    #[test]
    fn a_rail_entry_shows_its_live_count_and_a_block_in_a_background_tile() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.name = "codex".into();
        t.engine = EngineId::Codex;
        t.model = "gpt-5".into();
        t.enforced = Some(true);
        let t0 = Utc::now();
        let mut events = Vec::new();
        for i in 0..11 {
            events.extend(shell_call(
                t.id,
                t0,
                100,
                &format!("step {i}"),
                VerdictKind::Allow,
                "policy rule 3",
            ));
        }
        events.extend(shell_call(
            t.id,
            t0,
            0,
            "rm -rf /",
            VerdictKind::Deny,
            "no removes",
        ));
        for e in events {
            t.apply(e);
        }
        let card: Vec<String> = card_lines(&t, false, false, 40, false, ON)
            .iter()
            .map(|l| text(l).trim_end().to_string())
            .collect();
        assert!(card[0].contains("codex"), "{card:?}");
        assert!(card[1].contains("Codex · active · gpt-5"), "{card:?}");
        assert!(card[2].contains("12 checked · 1 blocked"), "{card:?}");
        // No block, no blocked count on an observed agent: the count alone.
        let mut quiet = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        quiet.engine = EngineId::Codex;
        quiet.enforced = Some(false);
        for e in shell_call(
            quiet.id,
            t0,
            100,
            "ls",
            VerdictKind::Allow,
            govrun_core::RECORDED_RULE,
        ) {
            quiet.apply(e);
        }
        let card: Vec<String> = card_lines(&quiet, false, false, 40, false, ON)
            .iter()
            .map(|l| text(l).trim().to_string())
            .collect();
        assert_eq!(card[2], "1 recorded", "{card:?}");
    }

    /// True for a list row's text: ` glyph  name · fact · state`, one or
    /// two spaces after the glyph, every part non-empty, no part holding a
    /// double space (the in-flight row's time slot aside).
    fn is_rhythm_row(row: &str) -> bool {
        // The row's right end holds its duration and its `HH:MM`.
        let row = strip_stamp(row);
        let row = match row.rsplit_once("  ") {
            Some((w, time)) if time.trim().ends_with(" s") || time.trim().ends_with("min") => {
                w.trim_end().to_string()
            }
            _ => row,
        };
        let row = row.as_str();
        let Some(rest) = row
            .strip_prefix(' ')
            .or_else(|| row.strip_prefix(SELECTED_MARKER))
        else {
            return false;
        };
        let Some((glyphs, words)) = rest.split_once(' ') else {
            return false;
        };
        if glyphs.is_empty() || glyphs.chars().any(char::is_alphanumeric) {
            return false;
        }
        let parts: Vec<&str> = words.trim_end().split(" · ").collect();
        parts.len() >= 2
            && parts
                .iter()
                .all(|p| !p.trim().is_empty() && !p.contains("  "))
    }

    /// The column's rhythm, linted: every call row reads `glyph name ·
    /// fact · state`, every list heading carries its count, and no two
    /// blank lines follow each other.
    fn lint_column(lines: &[String]) {
        for pair in lines.windows(2) {
            assert!(
                !(pair[0].trim().is_empty() && pair[1].trim().is_empty()),
                "a double blank line: {lines:?}"
            );
        }
        // Each section opens on its labelled rule `─ Name ─…`.
        let head_of = |l: &str| l.trim().trim_start_matches("─ ").to_string();
        for l in lines {
            let head = head_of(l);
            for list in ["Tool Calls", "Approval Inbox"] {
                if let Some(count) = head.strip_prefix(list) {
                    let count = count.trim_start();
                    assert!(
                        count
                            .strip_prefix('(')
                            .is_some_and(|c| c.starts_with(|c: char| c.is_ascii_digit())),
                        "heading without a count: {l:?}"
                    );
                }
            }
        }
        for (i, l) in lines.iter().enumerate() {
            let tracked = lines
                .get(i + 1)
                .is_none_or(|n| !n.contains("not tracked") && !n.contains(EGRESS_NONE));
            if head_of(l).starts_with("Egress") && tracked {
                assert!(l.contains("Egress ("), "{l:?}");
            }
            assert!(
                !l.trim().starts_with("none") || l.trim() == EGRESS_NONE,
                "an empty state says what will appear: {l:?}"
            );
        }
        let from = lines
            .iter()
            .position(|l| l.contains("Tool Calls"))
            .expect("the tool calls rule");
        for l in lines[from + 1..]
            .iter()
            .take_while(|l| !l.trim_start().starts_with('─'))
        {
            // Reasons and key hints sit indented under their row; an
            // empty section is its one dim line.
            if l.starts_with("   ") || l.contains("no tool calls yet") || l.contains("no calls") {
                continue;
            }
            assert!(is_rhythm_row(l), "off the rhythm: {l:?} in {lines:?}");
        }
    }

    #[test]
    fn the_column_keeps_one_rhythm() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        assert!(is_rhythm_row(" ● bash · ls · recorded     0.4 s  14:02"));
        assert!(is_rhythm_row(" ◦ bash · cargo test · running    12 s"));
        assert!(!is_rhythm_row(" ● bash · ls  recorded"));
        assert!(!is_rhythm_row(" none yet"));
        let mut tasks = vec![
            crate::test_support::governed_task(true),
            crate::test_support::governed_task(false),
        ];
        for engine in [EngineId::Native, EngineId::ClaudeCode] {
            let mut t = task(TaskState::Running {
                since: std::time::Instant::now(),
            });
            t.engine = engine;
            tasks.push(t);
        }
        for enforced in [Some(true), None] {
            let mut t = task(TaskState::Running {
                since: std::time::Instant::now(),
            });
            t.enforced = enforced;
            t.engine = EngineId::Native;
            let t0 = Utc::now();
            for e in shell_call(
                t.id,
                t0,
                2100,
                "cargo test",
                VerdictKind::Allow,
                "policy rule 3",
            )
            .into_iter()
            .chain(shell_call(
                t.id,
                t0,
                0,
                "rm -rf /",
                VerdictKind::Deny,
                "no removes",
            ))
            .chain(
                shell_call(t.id, t0, 0, "git push", VerdictKind::Ask, "review pushes")
                    .into_iter()
                    .take(2),
            ) {
                t.apply(e);
            }
            tasks.push(t);
        }
        for t in &tasks {
            for w in [32usize, 36] {
                for connected in [false, true] {
                    let lines: Vec<String> =
                        column_lines_at(Some(t), connected, w, false, Wait::still(ON), ON)
                            .iter()
                            .map(text)
                            .collect();
                    lint_column(&lines);
                }
            }
        }
        // No agent: one muted sentence, never `nothing`/`none`.
        let empty: Vec<String> = column_lines(None, false, 36, ON).iter().map(text).collect();
        assert_eq!(empty.concat().trim(), COLUMN_EMPTY_NO_AGENT);
        // Every hint reads `key word`, two spaces between pairs.
        for pair in ASK_KEYS.split("  ") {
            let (k, w) = pair.split_once(' ').unwrap();
            assert_eq!(k.chars().count(), 1, "{pair}");
            assert!(w.chars().all(char::is_alphabetic), "{pair}");
        }
    }

    #[test]
    fn the_rail_keeps_one_rhythm() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (mut app, _, _) = two_pane_app();
        let order: Vec<usize> = (0..app.tasks.len()).collect();
        let (lines, _, _) = rail_block(&app, &order, 32, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        for pair in texts.windows(2) {
            assert!(
                !(pair[0].trim().is_empty() && pair[1].trim().is_empty()),
                "{texts:?}"
            );
        }
        // No borders inside the rail: its headings have no rule.
        assert!(texts.iter().all(|l| !l.contains('─')), "{texts:?}");
        assert!(!texts.iter().any(|l| l.contains("Agents")), "{texts:?}");
        let heading = texts.iter().find(|l| l.contains("running")).unwrap();
        assert!(heading.trim().starts_with("2 running"), "{heading}");
        // Empty: one muted sentence that says what will appear.
        app.tasks.clear();
        app.tiles = vec![None];
        app.selected = None;
        let (lines, _, _) = rail_block(&app, &[], 32, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(texts.iter().any(|l| l.trim() == RAIL_EMPTY), "{texts:?}");
        assert!(!texts.iter().any(|l| l.contains("no agents")), "{texts:?}");
    }

    #[test]
    fn the_three_width_tiers_are_each_a_layout() {
        use crate::layout::Rail;
        // 80: the harness alone, no column (`g` opens the drawer), no rail.
        // 120: harness and column. 165: rail, harness and column.
        for (w, rail, column) in [
            (80u16, Rail::Hidden, false),
            (120, Rail::Hidden, true),
            (165, Rail::Full, true),
            (200, Rail::Full, true),
        ] {
            let (mut app, a, _) = two_pane_app();
            native_lone_tile(&mut app, a);
            let o = app.layout_opts_at(w);
            assert_eq!(o.rail, rail, "{w}");
            assert_eq!(o.column, column, "{w}");
            let rows = screen_rows(&mut app, w, 45);
            let has = |s: &str| rows.iter().any(|l| l.contains(s));
            assert_eq!(
                has("Tool Calls (") || has("no tool calls yet"),
                column,
                "{w}: {rows:?}"
            );
            assert_eq!(has(" running · "), rail == Rail::Full, "{w}: {rows:?}");
            // Each tier is designed: the harness takes everything the
            // rail and the column leave, nothing is squeezed in between.
            let (_, r) = app.pane_rects[0];
            let col = if column {
                crate::layout::column_width(w).unwrap() + 1
            } else {
                0
            };
            let side = if rail == Rail::Full {
                crate::layout::rail_width(w) + 1
            } else {
                0
            };
            assert!(r.width + col + side + 4 >= w, "{w}: tile {}", r.width);
            assert!(r.width >= 76, "{w}: tile {}", r.width);
        }
    }

    /// The standalone word `govrun` in `row`, outside a path (`/govrun/`,
    /// `.govrun`, `govrun-view`).
    fn bare_govrun(row: &str) -> bool {
        row.match_indices("govrun").any(|(i, _)| {
            let before = row[..i].chars().next_back();
            let after = row[i + 6..].chars().next();
            let edge = |c: Option<char>| {
                c.is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '/' | '.' | '-' | '_')))
            };
            edge(before) && edge(after)
        })
    }

    #[test]
    fn the_launcher_says_govrun_once_and_calls_the_native_engine_harness() {
        assert!(bare_govrun("a govrun window"));
        assert!(!bare_govrun("/tmp/.govrun/x"));
        assert!(!bare_govrun("govrun-view"));
        for (w, h) in [(120u16, 40u16), (180, 45)] {
            let (mut app, a, b) = two_pane_app();
            app.tasks.retain(|t| t.id == a);
            native_lone_tile(&mut app, a);
            let mut t = crate::test_support::governed_task(true);
            t.id = a;
            t.name = "fix login".into();
            t.engine = EngineId::Native;
            t.screen = app.tasks[0].screen.clone();
            t.state = app.tasks[0].state;
            app.tasks[0] = t;
            let rows = screen_rows(&mut app, w, h);
            let all = rows.join("\n");
            // Once in the chrome (the header); elsewhere only as the
            // native engine's word, `GovRun harness` (or `GovRun` alone in
            // a narrow tab), never a bare `harness`.
            assert_eq!(rows[0].matches("GovRun").count(), 1, "{}", rows[0]);
            assert!(rows[0].contains("GovRun Launcher"), "{}", rows[0]);
            let body = rows[1..].join("\n");
            assert_eq!(
                body.matches("harness").count(),
                body.matches("GovRun harness").count(),
                "{w}x{h}:\n{all}"
            );
            for r in &rows {
                assert!(!bare_govrun(r), "{w}x{h}: {r}");
            }
            let _ = b;
        }
        // The form's chip says `GovRun harness`; the id stays `govrun`.
        assert_eq!(crate::app::Choice::Native.display(), "GovRun harness");
        assert_eq!(crate::app::Choice::Native.label(), "govrun");
    }

    /// The launcher says each thing once or twice on one screen:
    /// the task name, the model and the mode word.
    #[test]
    fn the_launcher_does_not_repeat_the_name_the_model_or_the_mode() {
        for (w, h) in [(120u16, 30u16), (180, 45)] {
            let (mut app, a, _) = two_pane_app();
            for t in &mut app.tasks {
                if t.id == a {
                    t.name = "quicksort".into();
                    t.model = "claude-sonnet-5".into();
                    t.engine = EngineId::Native;
                    t.enforced = Some(false);
                }
            }
            native_lone_tile(&mut app, a);
            let all = screen_rows(&mut app, w, h).join("\n");
            let name = all.matches("quicksort").count();
            let model = all.matches("claude-sonnet-5").count();
            let mode = all.matches("observed").count();
            assert!(name <= 3, "{w}x{h}: name x{name}\n{all}");
            assert!(model <= 2, "{w}x{h}: model x{model}\n{all}");
            assert!(mode <= 2, "{w}x{h}: mode x{mode}\n{all}");
            // The product and the repo are not repeated either.
            assert!(all.matches("GovRun").count() <= 2, "{w}x{h}\n{all}");
            assert!(!all.contains("Agents ("), "{w}x{h}\n{all}");
        }
    }

    #[test]
    fn a_lone_card_named_like_its_repo_drops_the_group_line() {
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let repo = crate::model::basename(&app.ctx.cwd);
        app.branch = Some("feat/demo*".into());
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.name = repo.clone();
        t.model = "claude-sonnet-5".into();
        t.engine = EngineId::Native;
        app.tasks.push(t);
        let order = app.order();
        let (lines, _, _) = rail_block(&app, &order, 44, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert_eq!(
            texts.iter().filter(|l| l.contains(&repo)).count(),
            1,
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|l| l.trim() == "active · claude-sonnet-5 · feat/demo*"),
            "{texts:?}"
        );
        // Another name: the group line stays.
        app.tasks[0].name = "other".into();
        let (lines, _, _) = rail_block(&app, &order, 44, false, ON);
        let texts: Vec<String> = lines.iter().map(text).collect();
        assert!(
            texts
                .iter()
                .any(|l| l.trim() == format!("{repo} · feat/demo*")),
            "{texts:?}"
        );
    }

    fn collapsed_app() -> (App, Uuid) {
        let (mut app, a, _) = two_pane_app();
        app.tasks.truncate(1);
        app.tasks[0].engine = EngineId::Native;
        app.tasks[0].enforced = Some(true);
        app.tiles = vec![Some(a)];
        app.selected = Some(a);
        app.column_on = false;
        (app, a)
    }

    fn press_g(app: &mut App) {
        app.on_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('g'),
                crossterm::event::KeyModifiers::NONE,
            ),
        ));
    }

    #[test]
    fn governance_is_collapsed_by_default_and_the_config_key_opens_it() {
        let mut ctx = crate::test_support::context();
        ctx.governance_open = false;
        assert!(!App::new(ctx, (20, 60)).column_on);
        let mut ctx = crate::test_support::context();
        ctx.governance_open = true;
        assert!(App::new(ctx, (20, 60)).column_on);
    }

    #[test]
    fn the_collapsed_strip_is_on_the_header_row_and_drops_parts_by_width() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (mut app, _) = collapsed_app();
        for w in [120u16, 180] {
            let rows = screen_rows(&mut app, w, 30);
            assert!(
                rows[0].starts_with(" ◆ GovRun Launcher 0.1.0"),
                "{}",
                rows[0]
            );
            assert!(
                rows[0]
                    .trim_end()
                    .ends_with("governance · 0 checked · 0 waiting   g opens"),
                "{w}: {}",
                rows[0]
            );
            assert!(!rows.iter().any(|r| r.contains("╭ governance")), "{w}");
        }
        // Under 100 columns: no hint, then only the recorded count.
        let rows = screen_rows(&mut app, 99, 30);
        assert!(!rows[0].contains("g opens"), "{}", rows[0]);
        assert!(rows[0].contains("governance · 0 checked"), "{}", rows[0]);
    }

    #[test]
    fn the_strip_hint_names_ctrl_g_while_keys_go_to_a_tile() {
        govrun_tui::glyphs::force(Some(false));
        let (mut app, _) = collapsed_app();
        // The launcher has the keys: `g` opens.
        app.typing = false;
        let rows = screen_rows(&mut app, 120, 30);
        assert!(rows[0].trim_end().ends_with("   g opens"), "{}", rows[0]);
        // A tile has them: `g` would be typed into it.
        app.typing = true;
        let rows = screen_rows(&mut app, 120, 30);
        assert!(
            rows[0].trim_end().ends_with("   Ctrl-G, then g"),
            "{}",
            rows[0]
        );
        assert!(!rows[0].contains("g opens"), "{}", rows[0]);
        // Under 100 columns the hint still goes.
        let rows = screen_rows(&mut app, 99, 30);
        assert!(!rows[0].contains("then g"), "{}", rows[0]);
    }

    #[test]
    fn g_opens_and_closes_the_collapsed_column() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (mut app, _) = collapsed_app();
        screen_rows(&mut app, 120, 30);
        press_g(&mut app);
        let rows = screen_rows(&mut app, 120, 30);
        assert!(app.column_on);
        assert!(rows.iter().any(|r| r.contains("╭ governance")), "{rows:?}");
        assert!(!rows[0].contains("g opens"), "{}", rows[0]);
        press_g(&mut app);
        let rows = screen_rows(&mut app, 120, 30);
        assert!(!app.column_on);
        assert!(rows[0].contains("g opens"), "{}", rows[0]);
    }

    #[test]
    fn an_ask_opens_the_column_once_and_a_block_only_colours_the_strip() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (mut app, a) = collapsed_app();
        // A block: the strip counts it, the column stays collapsed.
        for e in shell_call(a, Utc::now(), 0, "rm -rf /", VerdictKind::Deny, "floor") {
            app.tasks[0].apply(e);
        }
        let rows = screen_rows(&mut app, 180, 45);
        assert!(!app.column_on, "a block does not open it");
        assert!(rows[0].contains("1 blocked"), "{}", rows[0]);
        // An ask opens it.
        for e in shell_call(a, Utc::now(), 1, "git push", VerdictKind::Ask, "review")
            .into_iter()
            .take(2)
        {
            app.tasks[0].apply(e);
        }
        let rows = screen_rows(&mut app, 180, 45);
        assert!(app.column_on, "an ask opens the column");
        assert!(rows.iter().any(|r| r.contains("╭ governance")), "{rows:?}");
        // The user closes it with `g`: it stays closed while the ask waits.
        press_g(&mut app);
        screen_rows(&mut app, 180, 45);
        assert!(!app.column_on, "closed by the user, it stays closed");
    }

    #[test]
    fn collapsed_tiles_take_the_full_width() {
        let (mut app, _) = collapsed_app();
        screen_rows(&mut app, 120, 30);
        let closed = app.pane_rects[0].1.width;
        app.column_on = true;
        screen_rows(&mut app, 120, 30);
        let open = app.pane_rects[0].1.width;
        assert!(closed > open + 20, "{closed} vs {open}");
    }

    #[test]
    fn the_foot_keeps_the_branch_longest() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.enforced = Some(true);
        let git = "feat/217* ↑2 ↓1 · worktree";
        let cwd = std::path::Path::new("/w/shop-api");
        for w in 24..=110usize {
            let (left, right) = pane_foot(&t, cwd, Some(git), w, ON);
            let l = text(&left);
            assert!(left.width() + right.width() <= w, "{w}: {l}");
            // The time always stays; the folder and the state word are
            // not here at any width.
            assert!(l.contains(&elapsed_text(&t)), "{w}: {l}");
            assert!(!l.contains("shop-api") && !l.contains("active"), "{w}: {l}");
            // The extras go before the branch does.
            if l.contains("↑2") {
                assert!(
                    l.contains("feat/217*") && l.contains("worktree"),
                    "{w}: {l}"
                );
            }
        }
        let (left, _) = pane_foot(&t, cwd, Some(git), 110, ON);
        assert!(
            text(&left).starts_with(" feat/217* ↑2 ↓1 · worktree · "),
            "{}",
            text(&left)
        );
        // Home reads `~`.
        if let Some(home) = std::env::var_os("HOME") {
            let p = std::path::PathBuf::from(home).join("src/govrun");
            assert_eq!(folder_text(&p), "~/src/govrun");
        }
    }

    #[test]
    fn the_bare_tier_keeps_the_zone_under_the_terminal() {
        let (mut app, _, _) = two_pane_app();
        let rows = screen_rows(&mut app, 80, 24);
        let (_, inner) = app.pane_rects[0];
        let foot = &rows[usize::from(inner.bottom())];
        // The bare tier's foot is the branch (when there is one), the time
        // and the zone word: the folder and the state word are not here.
        assert!(foot.contains("watch only"), "{foot}\n{}", rows.join("\n"));
        assert!(!foot.contains("active"), "{foot}");
        // The hosted harness with no folder recorded yet is watched as
        // the view's own folder.
        app.tasks[0].cwd = std::path::PathBuf::new();
        assert_eq!(app.git_dir_of(&app.tasks[0]), app.ctx.cwd);
    }

    /// A two-agent app whose first agent (native, enforced) has an open
    /// ask, drawn at 180x45 so the column shows.
    fn asking_app() -> (App, Uuid, Uuid) {
        let (mut app, a, b) = two_pane_app();
        for t in &mut app.tasks {
            t.engine = EngineId::Native;
            t.enforced = Some(true);
        }
        let t0 = Utc::now();
        for id in [a, b] {
            let i = app.tasks.iter().position(|t| t.id == id).unwrap();
            for e in shell_call(id, t0, 0, "git push", VerdictKind::Ask, "review pushes")
                .into_iter()
                .take(2)
            {
                app.tasks[i].apply(e);
            }
        }
        app.tiles = vec![Some(a)];
        app.focus = 0;
        app.selected = Some(a);
        screen_rows(&mut app, 180, 45);
        (app, a, b)
    }

    #[test]
    fn the_column_focus_never_answers_for_another_agent() {
        let (mut app, _, b) = asking_app();
        app.on_event(key_ev(crossterm::event::KeyCode::Tab));
        assert_eq!(app.column_focus(), Some(0));
        // Another agent inspected (a rail pick rebinds the tile): `y`
        // reaches nobody.
        app.show_in_focus(Some(b));
        assert_eq!(app.column_focus(), None);
        app.on_event(key_ev(crossterm::event::KeyCode::Char('y')));
        assert!(app.sent.is_empty(), "{:?}", app.sent);
        // A focus left over on the old agent is dropped, not reused.
        let (mut app, a, b) = asking_app();
        app.on_event(key_ev(crossterm::event::KeyCode::Tab));
        app.selected = Some(b);
        app.tiles = vec![Some(b)];
        assert_ne!(app.inspected_task().unwrap().id, a);
        app.on_event(key_ev(crossterm::event::KeyCode::Char('y')));
        assert!(app.sent.is_empty(), "{:?}", app.sent);
        assert_eq!(app.column_row, None);
    }

    #[test]
    fn the_counts_row_sits_right_under_the_face_line() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        t.engine = EngineId::Native;
        let col: Vec<String> = column_lines(Some(&t), false, 36, ON)
            .iter()
            .map(text)
            .collect();
        assert!(col[0].contains("waiting"), "{col:?}");
        // On screen: the inner row after the Warden's face line.
        let mut app = App::new(crate::test_support::context(), (20, 60));
        let g = crate::test_support::governed_task(false);
        let id = g.id;
        app.tasks.push(g);
        app.tiles = vec![Some(id)];
        app.selected = Some(id);
        app.set_terminal_size(180, 45);
        let rows = screen_rows(&mut app, 180, 45);
        let top = rows
            .iter()
            .position(|r| r.contains(COLUMN_TITLE))
            .expect("column title");
        assert!(rows[top + 2].contains("recorded"), "{rows:#?}");
    }

    #[test]
    fn tab_needs_a_column_on_screen_and_a_resize_takes_the_focus() {
        let (mut app, _, _) = asking_app();
        // 80 columns: no column, `Tab` gives nothing the keys.
        screen_rows(&mut app, 80, 24);
        app.on_event(key_ev(crossterm::event::KeyCode::Tab));
        assert_eq!(app.column_row, None);
        assert!(app.message.is_some());
        // Wide: the focus is taken; shrunk below the column: it goes.
        screen_rows(&mut app, 180, 45);
        app.on_event(key_ev(crossterm::event::KeyCode::Tab));
        assert!(app.column_row.is_some());
        screen_rows(&mut app, 80, 24);
        assert_eq!(app.column_row, None);
        app.on_event(key_ev(crossterm::event::KeyCode::Char('y')));
        assert!(app.sent.is_empty());
    }

    #[test]
    fn only_the_newest_open_ask_takes_the_answer_keys() {
        let (mut app, a, _) = asking_app();
        let t0 = Utc::now();
        for e in shell_call(a, t0, 0, "rm -rf /", VerdictKind::Ask, "review removes")
            .into_iter()
            .take(2)
        {
            app.tasks[0].apply(e);
        }
        app.on_event(key_ev(crossterm::event::KeyCode::Tab));
        assert_eq!(app.column_focus(), Some(1), "Tab lands on the newest ask");
        app.on_event(key_ev(crossterm::event::KeyCode::Char('k')));
        assert_eq!(app.column_focus(), Some(0));
        app.on_event(key_ev(crossterm::event::KeyCode::Char('y')));
        assert!(app.sent.is_empty());
        assert_eq!(app.message.as_deref(), Some("answer the newest ask first"));
        app.on_event(key_ev(crossterm::event::KeyCode::Char('j')));
        app.on_event(key_ev(crossterm::event::KeyCode::Char('y')));
        assert_eq!(app.sent, vec![b"y".to_vec()]);
    }

    #[test]
    fn the_column_scrolls_to_keep_the_focused_row_on_screen() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        // 30 lines in 10 rows, focus on line 20: it is in the window, and
        // not under the `… more` row.
        let skip = column_window(30, 10, 0, Some(20));
        assert!(skip <= 20 && 20 < skip + 9, "{skip}");
        // Scrolled past it: back up to it.
        assert_eq!(column_window(30, 10, 18, Some(4)), 4);
        // At the end, the last row is a line again.
        assert_eq!(column_window(30, 10, 0, Some(29)), 20);
        // No focus: the wheel's scroll, clamped.
        assert_eq!(column_window(30, 10, 99, None), 20);
        assert_eq!(column_window(5, 10, 3, None), 0);
    }

    #[test]
    fn an_agent_with_no_folder_shares_the_views_heading() {
        let (mut app, _, _) = two_pane_app();
        app.tasks[0].cwd = std::path::PathBuf::new();
        app.tasks[1].cwd = app.ctx.cwd.clone();
        let order = app.order();
        let (lines, _, _) = rail_block(&app, &order, 32, false, ON);
        let base = crate::model::basename(&app.ctx.cwd);
        let n = lines
            .iter()
            .filter(|l| text(l).trim_start().starts_with(&base))
            .count();
        assert_eq!(n, 1, "{:?}", lines.iter().map(text).collect::<Vec<_>>());
    }

    fn found(id: EngineId) -> govrun_engines::Detected {
        govrun_engines::Detected {
            id,
            path: PathBuf::from("/usr/bin/true"),
            version: None,
        }
    }

    #[test]
    fn the_rail_offers_another_engine_and_each_word_opens_the_form_on_it() {
        let (mut app, _, _) = two_pane_app();
        app.ctx.detected = vec![found(EngineId::Codex), found(EngineId::ClaudeCode)];
        let rows = screen_rows(&mut app, 180, 45);
        let y = rows
            .iter()
            .position(|r| r.contains("n  run another engine · Claude Code"))
            .unwrap_or_else(|| panic!("{}", rows.join("\n")));
        // Under the agents (after the last card), inside the Agents frame.
        let last_card = rows.iter().rposition(|r| r.contains("docs pass")).unwrap();
        assert!(y > last_card, "{}", rows.join("\n"));
        let at = |s: &str| {
            rows[y]
                .find(s)
                .map(|b| rows[y][..b].chars().count() as u16)
                .unwrap()
        };
        // The rail keeps the words that fit (codex goes at this width).
        assert!(!rows[y].contains("Codex"), "{}", rows[y]);
        let (x_line, x_word) = (at("run another"), at("Claude Code"));
        let y = y as u16;
        assert_eq!(app.hit(x_line, y), Some(Target::NewAgent(None)));
        assert_eq!(
            app.hit(x_word, y),
            Some(Target::NewAgent(Some(EngineId::ClaudeCode)))
        );
        // The line opens the form on the harness; a word, on its engine.
        app.on_mouse(mouse(left_down(), x_line, y));
        let form = app.form.as_ref().expect("form");
        assert!(matches!(form.choice(), crate::app::Choice::Native));
        app.form = None;
        app.on_mouse(mouse(left_down(), x_word, y));
        let form = app.form.as_ref().expect("form");
        assert!(
            matches!(form.choice(), crate::app::Choice::Engine(d) if d.id == EngineId::ClaudeCode),
            "{:?}",
            form.choice().label()
        );
    }

    #[test]
    fn a_narrow_rail_says_another_engine_and_sits_above_done() {
        let engines = [EngineId::ClaudeCode, EngineId::Codex, EngineId::OpenCode];
        let (line, words) = another_engine_line(&engines, 60, ON);
        assert_eq!(
            text(&line),
            " n  run another engine · Claude Code · Codex · OpenCode"
        );
        assert_eq!(words.len(), 3);
        let (line, words) = another_engine_line(&engines, 40, ON);
        assert_eq!(text(&line), " n  run another engine · Claude Code");
        assert_eq!(words.len(), 1);
        let (line, words) = another_engine_line(&engines, 18, ON);
        assert_eq!(text(&line), " n  another engine");
        assert!(words.is_empty());
        // Above Done when there is one.
        let (mut app, _, _) = two_pane_app();
        let mut done = task(fin(Some(0)));
        done.name = "old".into();
        app.tasks.push(done);
        let order = app.order();
        let b = rail_block_full(&app, &order, 32, false, ON);
        let texts: Vec<String> = b.lines.iter().map(text).collect();
        let offer = texts
            .iter()
            .position(|l| l.contains("another engine"))
            .unwrap();
        let done_at = texts.iter().position(|l| l.contains("Done (")).unwrap();
        assert!(offer < done_at, "{texts:?}");
        assert_eq!(b.targets[offer], Some(Target::NewAgent(None)));
    }

    #[test]
    fn the_form_starts_on_the_harness_and_marks_the_repo_engine() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join(".claude")).unwrap();
        let mut app = App::new(crate::test_support::context_in(d.path()), (20, 60));
        app.ctx.detected = vec![found(EngineId::ClaudeCode)];
        app.open_form();
        assert!(matches!(
            app.form.as_ref().unwrap().choice(),
            crate::app::Choice::Native
        ));
        let rows = screen_rows(&mut app, 180, 45);
        let chips = rows
            .iter()
            .find(|r| r.contains("found .claude"))
            .unwrap_or_else(|| panic!("{}", rows.join("\n")));
        assert!(chips.contains("GovRun harness"), "{chips}");
        assert!(chips.contains("found .claude"), "{chips}");
        assert!(
            chips.find("claude-code") < chips.find("found .claude"),
            "{chips}"
        );
    }

    #[test]
    fn the_recent_table_keeps_its_columns_for_the_harness() {
        let (mut app, _, _) = two_pane_app();
        let mut t = task(fin(Some(0)));
        t.engine = EngineId::Native;
        t.name = "old run".into();
        t.model = "claude-sonnet-5".into();
        app.tasks.push(t);
        let lines: Vec<String> = recent_lines(&app, 120, 10, ON).iter().map(text).collect();
        let head = lines.iter().find(|l| l.contains("Model")).unwrap();
        let row = lines.iter().find(|l| l.contains("old run")).unwrap();
        let col = |l: &str, s: &str| l[..l.find(s).unwrap()].chars().count();
        assert_eq!(col(row, "claude-sonnet-5"), col(head, "Model"), "{row}");
        assert_eq!(col(row, "GovRun"), col(head, "Engine"), "{row}");
    }

    /// Enforced native agent `a` of an [`asking_app`]-like app with no
    /// events yet, drawn once so the Warden has seen it.
    fn warden_app() -> (App, Uuid) {
        let (mut app, a, _) = two_pane_app();
        app.tasks.truncate(1);
        app.tasks[0].engine = EngineId::Native;
        app.tasks[0].enforced = Some(true);
        app.tiles = vec![Some(a)];
        app.selected = Some(a);
        screen_rows(&mut app, 180, 45);
        (app, a)
    }

    #[test]
    fn every_recorded_ask_block_and_flag_plays_exactly_one_reaction() {
        let (mut app, a) = warden_app();
        let t0 = Utc::now();
        let mut n = 0;
        for i in 0..3 {
            let mut evs = shell_call(a, t0, 0, &format!("rm {i}"), VerdictKind::Deny, "floor");
            evs.extend(
                shell_call(a, t0, 0, &format!("push {i}"), VerdictKind::Ask, "review")
                    .into_iter()
                    .take(2),
            );
            evs.push(ev_at(
                a,
                t0,
                EventKind::Flag {
                    severity: govrun_core::Severity::High,
                    rule: "secret".into(),
                    what: "key".into(),
                    where_to: None,
                },
            ));
            n += 3;
            for e in evs {
                app.tasks[0].apply(e);
            }
            to_tick(&mut app, 10 * (i + 1));
        }
        assert_eq!(app.reactions_played.len(), n, "{:?}", app.reactions_played);
        // Looking again plays nothing more.
        app.note_warden();
        to_tick(&mut app, 100);
        assert_eq!(app.reactions_played.len(), n);
        // A replayed or resumed session (recorded before the view
        // opened): none.
        let (mut app, _) = warden_app();
        let mut old = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        old.enforced = Some(true);
        let id = old.id;
        let long_ago = t0 - chrono::Duration::hours(1);
        for e in shell_call(id, long_ago, 0, "rm x", VerdictKind::Deny, "floor") {
            old.apply(e);
        }
        app.tasks.push(old);
        app.note_warden();
        to_tick(&mut app, 5);
        assert!(
            app.reactions_played.is_empty(),
            "{:?}",
            app.reactions_played
        );
    }

    #[test]
    fn the_warden_slot_never_moves_a_row() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let (mut app, a) = warden_app();
        let before = screen_rows(&mut app, 180, 45);
        // A run starts: a model call goes out.
        let mut e = ev(EventKind::ModelCallStarted {
            tokens_estimate: 10,
        });
        e.task_id = a;
        app.tasks[0].apply(e);
        let running = screen_rows(&mut app, 180, 45);
        // From the row above the column's frame (its top border sits on
        // the tiles' top border row).
        let col = |rows: &[String]| -> Vec<String> {
            let frame = rows
                .iter()
                .position(|r| r.contains("╭ governance"))
                .expect("frame");
            rows[frame - 1..]
                .iter()
                .map(|r| r.chars().skip(180 - 38).collect())
                .collect()
        };
        let (b, r) = (col(&before), col(&running));
        let at = |rows: &[String], s: &str| rows.iter().position(|l| l.contains(s));
        // The state row: the strip face then the word, no dots.
        assert!(r[2].contains("◌_◌  thinking"), "{r:?}");
        assert!(!r[2].contains('●'), "{r:?}");
        assert!(b[2].contains("idle"), "{b:?}");
        assert_eq!(
            at(&b, "GovRun harness"),
            at(&r, "GovRun harness"),
            "{b:?}\n{r:?}"
        );
        // A block plays: only the slot's rows differ from the same frame
        // without the reaction; the verdict rows are the same.
        let t0 = Utc::now();
        for e in shell_call(a, t0, 0, "rm -rf /", VerdictKind::Deny, "floor") {
            app.tasks[0].apply(e);
        }
        to_tick(&mut app, 1);
        assert!(app.reactions.contains_key(&a));
        let playing = col(&screen_rows(&mut app, 180, 45));
        assert!(playing[2].contains("blocked · floor"), "{playing:?}");
        app.reactions.clear();
        let still = col(&screen_rows(&mut app, 180, 45));
        for (i, (x, y)) in playing.iter().zip(&still).enumerate() {
            if i != 2 {
                assert_eq!(x, y, "row {i}");
            }
        }
    }

    #[test]
    fn the_slot_is_one_strip_row_and_draws_plain() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        use govrun_mascot::WardenState;
        let v = WardenView {
            state: WardenState::Waiting,
            tick: 0,
            word: "waiting on m · 4 s".into(),
        };
        let one = warden_lines(&v, 30, ON);
        assert_eq!(one.len(), 1);
        assert!(text(&one[0]).contains("waiting on m · 4 s"));
        // Plain: ASCII-safe face, no colour.
        let plain = warden_lines(&v, 30, OFF);
        let face: String = text(&plain[0]).chars().take(5).collect();
        assert!(face.is_ascii(), "{face}");
        assert!(plain[0].spans.iter().all(|s| s.style.fg.is_none()));
        // Each frame of the strip is 5 wide in every state, one row.
        for s in [WardenState::Idle, WardenState::Blocked, WardenState::Ask] {
            for tick in 0..30 {
                let v = WardenView {
                    state: s,
                    tick,
                    word: String::new(),
                };
                let rows = warden_lines(&v, 30, ON);
                assert_eq!(rows.len(), 1);
                assert_eq!(text(&rows[0]).width(), 5, "{s:?} {tick}");
            }
        }
        // Idle and no agent: the same one row with the face and the word.
        let idle = WardenView {
            state: WardenState::Idle,
            tick: 0,
            word: "idle".into(),
        };
        assert!(
            text(&warden_lines(&idle, 30, ON)[0])
                .trim_end()
                .ends_with("  idle")
        );
        assert!(text(&warden_lines(&idle, 30, ON)[0]).starts_with(" ◉_◉ "));
    }

    #[test]
    fn a_narrow_slot_keeps_the_model_and_the_time() {
        let v = WardenView {
            state: govrun_mascot::WardenState::Waiting,
            tick: 0,
            word: "waiting on claude-sonnet-5 · 2 s".into(),
        };
        let mid = text(&warden_lines(&v, 34, ON)[0]);
        assert!(mid.ends_with("claude-sonnet-5 · 2 s"), "{mid}");
        let narrow = text(&warden_lines(&v, 24, ON)[0]);
        assert!(narrow.ends_with("waiting · 2 s"), "{narrow}");
        let wide = text(&warden_lines(&v, 60, ON)[0]);
        assert!(wide.ends_with("waiting on claude-sonnet-5 · 2 s"), "{wide}");
    }

    #[test]
    fn the_slot_row_says_thinking_and_the_time_with_no_dots() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let v = WardenView {
            state: govrun_mascot::WardenState::Waiting,
            tick: 3,
            word: "thinking · 4 s".into(),
        };
        let row = text(&warden_lines(&v, 34, OFF)[0]);
        assert!(row.ends_with(" thinking · 4 s"), "{row}");
        assert!(!row.contains('●'), "{row}");
    }

    fn deny(a: Uuid) -> Vec<Event> {
        shell_call(a, Utc::now(), 0, "rm -rf /", VerdictKind::Deny, "floor")
    }

    fn flag(a: Uuid) -> Event {
        ev_at(
            a,
            Utc::now(),
            EventKind::Flag {
                severity: govrun_core::Severity::High,
                rule: "secret".into(),
                what: "key".into(),
                where_to: None,
            },
        )
    }

    #[test]
    fn a_block_outranks_a_flag_and_an_answer_queues_after_it() {
        use govrun_mascot::WardenState as W;
        // Deny then flag in one poll, and flag then deny: blocked shows.
        for deny_first in [true, false] {
            let (mut app, a) = warden_app();
            let mut evs = deny(a);
            if deny_first {
                evs.push(flag(a));
            } else {
                evs.insert(0, flag(a));
            }
            for e in evs {
                app.tasks[0].apply(e);
            }
            to_tick(&mut app, 1);
            assert_eq!(
                app.reactions[&a].state,
                W::Blocked,
                "deny first {deny_first}"
            );
            let v = warden_view(&app, Some(&app.tasks[0]));
            assert!(v.word.starts_with("blocked"), "{}", v.word);
        }
        // An answer during a block does not cut it short, and plays
        // nothing of its own: after the block, the derived state.
        let (mut app, a) = warden_app();
        for e in deny(a) {
            app.tasks[0].apply(e);
        }
        to_tick(&mut app, 1);
        app.tasks[0].apply(ev_at(
            a,
            Utc::now(),
            EventKind::AskResolved {
                ask_id: "x".into(),
                answer: "allow".into(),
                via: None,
            },
        ));
        to_tick(&mut app, 2);
        assert_eq!(app.reactions[&a].state, W::Blocked);
        assert_eq!(app.reactions_played.len(), 1, "{:?}", app.reactions_played);
        // The block holds across ticks until a key; done plays 2 s.
        assert_eq!(crate::app::reaction_ticks(W::Blocked), u32::MAX);
        assert_eq!(
            crate::app::reaction_ticks(W::Done),
            govrun_mascot::DONE_TICKS
        );
        to_tick(&mut app, 2_000);
        assert_eq!(app.reactions[&a].state, W::Blocked);
        app.on_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Null,
                crossterm::event::KeyModifiers::NONE,
            ),
        ));
        to_tick(&mut app, 2_001);
        assert!(app.reactions.is_empty());
        assert!(app.reactions_queued.is_empty());
        assert_eq!(warden_view(&app, Some(&app.tasks[0])).state, W::Idle);
        // A pending ask shows before a reaction: the user must answer it.
        let (mut app, a) = warden_app();
        for e in deny(a) {
            app.tasks[0].apply(e);
        }
        for e in shell_call(a, Utc::now(), 0, "push", VerdictKind::Ask, "review")
            .into_iter()
            .take(2)
        {
            app.tasks[0].apply(e);
        }
        to_tick(&mut app, 1);
        assert!(app.reactions.contains_key(&a));
        assert_eq!(warden_view(&app, Some(&app.tasks[0])).state, W::Ask);
    }

    #[test]
    fn reduced_motion_draws_a_held_block_and_lets_it_go_on_a_key() {
        let (mut app, a) = warden_app();
        app.reduced_motion = true;
        for e in deny(a) {
            app.tasks[0].apply(e);
        }
        assert!(to_tick(&mut app, 1), "the start is drawn");
        // Held still while it waits for a key.
        to_tick(&mut app, 60);
        assert_eq!(
            warden_view(&app, Some(&app.tasks[0])).state,
            govrun_mascot::WardenState::Blocked
        );
        app.on_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Null,
                crossterm::event::KeyModifiers::NONE,
            ),
        ));
        assert!(app.reactions.is_empty());
        assert!(
            !warden_view(&app, Some(&app.tasks[0]))
                .word
                .contains("blocked")
        );
    }

    #[test]
    fn reactions_key_on_event_ids_not_counts() {
        let (mut app, a) = warden_app();
        for e in deny(a) {
            app.tasks[0].apply(e);
        }
        to_tick(&mut app, 1);
        assert_eq!(app.reactions_played.len(), 1);
        // A rewound re-read (the same events again): nothing new.
        let events = std::mem::take(&mut app.tasks[0].events);
        app.note_warden();
        app.tasks[0].events = events;
        to_tick(&mut app, 2);
        assert_eq!(app.reactions_played.len(), 1, "{:?}", app.reactions_played);
        // A block in the same pass as an agent's first sighting fires.
        let mut fresh = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        fresh.enforced = Some(true);
        let id = fresh.id;
        for e in deny(id) {
            fresh.apply(e);
        }
        app.tasks.push(fresh);
        to_tick(&mut app, 3);
        assert!(app.reactions_played.iter().any(|(t, _)| *t == id));
    }

    #[test]
    fn the_slot_never_moves_a_row_at_the_collapse_boundaries() {
        for (w, h) in [(23u16, 20u16), (24, 20), (30, 11), (30, 12)] {
            let (mut app, a) = warden_app();
            let area = Rect::new(0, 0, w, h);
            let k = 1;
            let lines = |app: &App| -> Vec<String> {
                column_frame_lines(app, Some(&app.tasks[0]), area, ON)
                    .0
                    .iter()
                    .map(text)
                    .collect()
            };
            let before = lines(&app);
            let mut e = ev(EventKind::ModelCallStarted {
                tokens_estimate: 10,
            });
            e.task_id = a;
            app.tasks[0].apply(e);
            let running = lines(&app);
            assert_eq!(before[k], running[k], "{w}x{h}: the agent row stays");
            for e in deny(a) {
                app.tasks[0].apply(e);
            }
            to_tick(&mut app, 1);
            let playing = lines(&app);
            app.reactions.clear();
            let still = lines(&app);
            assert_eq!(playing.len(), still.len(), "{w}x{h}");
            for i in k..playing.len() {
                assert_eq!(playing[i], still[i], "{w}x{h} row {i}");
            }
        }
    }

    #[test]
    fn a_running_sensor_reads_checking_and_the_column_counts_checks() {
        let (mut app, a) = warden_app();
        let now = Utc::now();
        app.tasks[0].apply(ev_at(
            a,
            now,
            EventKind::SensorStarted {
                command: " cargo clippy ".into(),
            },
        ));
        let v = warden_view(&app, Some(&app.tasks[0]));
        assert_eq!(v.state, govrun_mascot::WardenState::Sensor);
        assert_eq!(v.word, "checking cargo clippy");
        app.tasks[0].apply(ev_at(
            a,
            now,
            EventKind::SensorFinished {
                command: " cargo clippy ".into(),
                ok: false,
                elapsed_ms: 2100,
            },
        ));
        to_tick(&mut app, 1);
        let v = warden_view(&app, Some(&app.tasks[0]));
        assert_eq!(v.state, govrun_mascot::WardenState::Idle, "{}", v.word);
        assert!(app.reactions.is_empty(), "a failed check is not a reaction");
        assert!(app.reactions_played.is_empty());
        let col: Vec<String> = column_lines(Some(&app.tasks[0]), false, 36, ON)
            .iter()
            .map(text)
            .collect();
        assert!(
            col.iter().any(|l| l.trim() == "checks · 1 run · 1 failed"),
            "{col:?}"
        );
        assert!(
            col.iter().any(|l| l.trim() == "no tool calls yet"),
            "{col:?}"
        );
    }

    #[test]
    fn no_label_on_any_screen_is_all_caps() {
        // Words of four or more capitals: a label shouted, never an
        // acronym in content (`ML`, `CLI` are shorter).
        let shouted = |rows: &[String]| -> Vec<String> {
            rows.iter()
                .flat_map(|r| {
                    r.split(|c: char| !c.is_ascii_alphabetic())
                        .filter(|w| w.len() >= 4 && w.chars().all(|c| c.is_ascii_uppercase()))
                        .map(|w| format!("{w:?} in {r:?}"))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let (mut app, _, _) = two_pane_app();
        let mut done = task(fin(Some(0)));
        done.started_at = Some(Utc::now());
        let inspector: Vec<String> = summary_lines(&done, true, ON).iter().map(text).collect();
        app.tasks.push(done);
        for (w, h) in [(120, 30), (180, 45)] {
            let rows = screen_rows(&mut app, w, h);
            assert_eq!(shouted(&rows), Vec::<String>::new());
            app.help_open = true;
            let rows = screen_rows(&mut app, w, h);
            app.help_open = false;
            assert_eq!(shouted(&rows), Vec::<String>::new(), "keys overlay");
        }
        // The form's default name is the folder name, so the folder must
        // not be a random temp name: those can hold four capitals.
        let quiet = tempfile::tempdir().unwrap();
        let repo = quiet.path().join("quiet-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let mut home = App::new(crate::test_support::context_in(&repo), (20, 60));
        home.open_form();
        assert_eq!(
            shouted(&screen_rows(&mut home, 180, 45)),
            Vec::<String>::new()
        );
        assert_eq!(shouted(&inspector), Vec::<String>::new());
        let recent: Vec<String> = recent_lines(&app, 100, 10, ON).iter().map(text).collect();
        assert_eq!(shouted(&recent), Vec::<String>::new());
        assert!(recent.iter().any(|l| l.contains("Recent")), "{recent:?}");
    }

    // ---- the safety floor and auto-approve ----------

    fn floor_flag(what: &str) -> EventKind {
        EventKind::Flag {
            severity: govrun_core::Severity::Critical,
            rule: crate::model::FLOOR_RULE.into(),
            what: what.into(),
            where_to: None,
        }
    }

    fn floor_task() -> ViewTask {
        let t = crate::test_support::governed_task(true);
        with_events(
            t,
            vec![
                floor_flag("block · secret-exfiltration: a secret file leaves"),
                floor_flag("ask · network-new-host: collect.example is new"),
            ],
        )
    }

    #[test]
    fn a_floor_hit_is_its_own_column_row_blocked_in_danger_asked_in_warning() {
        let t = floor_task();
        let lines = column_lines(Some(&t), true, 48, ON);
        let find = |needle: &str| {
            lines
                .iter()
                .find(|l| text(l).trim() == needle)
                .unwrap_or_else(|| {
                    panic!(
                        "no {needle:?}: {:?}",
                        lines.iter().map(text).collect::<Vec<_>>()
                    )
                })
                .clone()
        };
        let fg = |l: &Line| l.style.patch(l.spans[0].style).fg;
        let blocked = find("floor · secret-exfiltration · blocked");
        assert_eq!(fg(&blocked), ON.fg(theme::DANGER).fg);
        let asked = find("floor · network-new-host · asked");
        assert_eq!(fg(&asked), ON.warning().fg);
        // Nothing when the floor never fired.
        let plain = crate::test_support::governed_task(true);
        assert!(
            !column_lines(Some(&plain), true, 48, ON)
                .iter()
                .any(|l| text(l).contains("floor ·"))
        );
    }

    #[test]
    fn the_counts_name_floor_blocks_apart_only_when_there_are_some() {
        let t = floor_task();
        assert_eq!(t.floor_blocks(), 1);
        assert!(
            counter_phrase(&t).ends_with(" · 1 floor"),
            "{}",
            counter_phrase(&t)
        );
        let card: String = counts_line(&t, 80, OFF)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(card.contains("1 floor"), "{card}");
        let plain = crate::test_support::governed_task(true);
        assert!(!counter_phrase(&plain).contains("floor"));
    }

    #[test]
    fn the_header_shows_auto_approve_in_warning_while_it_is_on() {
        let auto = |what: &str| EventKind::Flag {
            severity: govrun_core::Severity::Low,
            rule: crate::model::AUTO_APPROVE_RULE.into(),
            what: what.into(),
            where_to: None,
        };
        let t = with_events(crate::test_support::governed_task(true), vec![auto("on")]);
        assert!(t.auto_approve());
        assert!(t.flags.is_empty(), "a setting, not a flag");
        let off = with_events(
            crate::test_support::governed_task(true),
            vec![auto("on"), auto("off")],
        );
        assert!(!off.auto_approve());
        let line = header_line_auto("0.1.0", Some(("claude", "enforced")), true, 0, 140, ON);
        // Auto-approve stands in for the mode word, secondary
        // like it (the header's one colour is the ask colour's waiting).
        assert!(
            text(&line).contains("claude  auto-approve"),
            "{}",
            text(&line)
        );
        let word = line
            .spans
            .iter()
            .find(|s| s.content == AUTO_APPROVE_WORD)
            .unwrap();
        assert_eq!(word.style.fg, ON.secondary().fg);
        let line = header_line("0.1.0", Some(("claude", "enforced")), 0, 140, ON);
        assert!(!text(&line).contains(AUTO_APPROVE_WORD));
    }

    #[test]
    fn an_auto_approved_call_reads_allowed_auto_in_the_column() {
        let before = crate::test_support::governed_task(true).ask;
        let t = with_events(
            crate::test_support::governed_task(true),
            vec![
                EventKind::ToolCallStarted {
                    tool: "bash".into(),
                    summary: "bash · run".into(),
                    subject: "bash · ls".into(),
                },
                EventKind::Verdict {
                    tool: "bash".into(),
                    verdict: VerdictKind::Ask,
                    rule: Some("policy rule 1".into()),
                    reason: None,
                },
                EventKind::AskResolved {
                    ask_id: "c1".into(),
                    answer: "auto".into(),
                    via: None,
                },
                EventKind::Verdict {
                    tool: "bash".into(),
                    verdict: VerdictKind::Allow,
                    rule: Some("auto".into()),
                    reason: None,
                },
            ],
        );
        let rows = column_call_rows(&t);
        assert_eq!(rows.last().map(|r| r.word.as_str()), Some("allowed · auto"));
        assert_eq!(t.ask, before, "nothing more waits");
    }

    #[test]
    fn a_floor_flag_what_parses_to_its_row() {
        use crate::model::floor_row;
        assert_eq!(
            floor_row("block · audit-tamper: x").map(|r| r.text()),
            Some("floor · audit-tamper · blocked".to_string())
        );
        assert_eq!(
            floor_row("ask · privilege").map(|r| r.text()),
            Some("floor · privilege · asked".to_string())
        );
        assert_eq!(floor_row("nope"), None);
        assert_eq!(floor_row("block · Bad Name: x"), None);
    }

    #[test]
    fn the_auto_approve_setting_row_plays_no_warden_reaction() {
        let (mut app, a) = warden_app();
        let t0 = Utc::now();
        app.tasks[0].apply(ev_at(
            a,
            t0,
            EventKind::Flag {
                severity: govrun_core::Severity::Low,
                rule: crate::model::AUTO_APPROVE_RULE.into(),
                what: "on".into(),
                where_to: None,
            },
        ));
        to_tick(&mut app, 10);
        assert!(
            app.reactions_played.is_empty(),
            "{:?}",
            app.reactions_played
        );
    }

    /// The warden's reactions after one flag row of the given rule and
    /// severity.
    fn flag_reactions(rule: &str, severity: govrun_core::Severity) -> usize {
        let (mut app, a) = warden_app();
        app.tasks[0].apply(ev_at(
            a,
            Utc::now(),
            EventKind::Flag {
                severity,
                rule: rule.into(),
                what: "x".into(),
                where_to: None,
            },
        ));
        to_tick(&mut app, 10);
        app.reactions_played.len()
    }

    #[test]
    fn only_a_detector_flag_plays_the_flagged_face_not_a_setting_row() {
        use govrun_core::Severity::{Low, Medium};
        for setting in [
            "permission",
            "budget",
            "queue",
            "screens",
            "remote",
            "limit",
            "usage",
            "stale_ask",
            "floor_acknowledged",
            "read_grant",
            "web_grant",
            "user config · [web] fetch = allow",
            crate::model::AUTO_APPROVE_RULE,
        ] {
            assert_eq!(flag_reactions(setting, Low), 0, "{setting}");
        }
        assert_eq!(flag_reactions("egress_new_host", Low), 1);
        assert_eq!(flag_reactions("secret_in_output", Low), 1);
        assert_eq!(flag_reactions("large_change", Low), 1);
        assert_eq!(flag_reactions("destructive_shape_observed", Low), 1);
        assert_eq!(flag_reactions("write_outside_git", Low), 1);
        assert_eq!(flag_reactions(crate::model::FLOOR_RULE, Low), 1);
        assert_eq!(flag_reactions("some_unknown_rule", Medium), 1);
        assert_eq!(flag_reactions("some_unknown_rule", Low), 0);
    }

    #[test]
    fn an_auto_answer_leaves_another_calls_pending_ask_open() {
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        let started = |tool: &str| EventKind::ToolCallStarted {
            tool: tool.into(),
            summary: format!("{tool} · x"),
            subject: String::new(),
        };
        let verdict = |tool: &str, v: VerdictKind, rule: &str| EventKind::Verdict {
            tool: tool.into(),
            verdict: v,
            rule: Some(rule.into()),
            reason: None,
        };
        for k in [
            started("bash"),
            verdict("bash", VerdictKind::Ask, "policy rule 1"),
            EventKind::Ask {
                tool: "bash".into(),
                ask_id: "a".into(),
                justification: "policy rule 1".into(),
            },
            started("read"),
            verdict("read", VerdictKind::Ask, "policy rule 2"),
            EventKind::AskResolved {
                ask_id: "b".into(),
                answer: crate::model::AUTO_RULE.into(),
                via: None,
            },
            verdict("read", VerdictKind::Allow, crate::model::AUTO_RULE),
            // The person answers the bash ask afterwards.
            EventKind::AskResolved {
                ask_id: "a".into(),
                answer: "allow".into(),
                via: None,
            },
            verdict("bash", VerdictKind::Allow, "user"),
        ] {
            t.events.push(ev(k));
        }
        let tools: Vec<String> = flights(&t).1.into_iter().map(|f| f.tool).collect();
        assert_eq!(tools, ["bash", "read"], "the bash call was not dropped");
    }

    // ---- the design pass ------------------------------------

    #[test]
    fn the_column_separates_sections_with_labelled_rules() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        for e in shell_call(
            t.id,
            Utc::now(),
            1200,
            "cargo test",
            VerdictKind::Allow,
            govrun_core::RECORDED_RULE,
        ) {
            t.apply(e);
        }
        let lines: Vec<String> = column_lines(Some(&t), false, 34, ON)
            .iter()
            .map(|l| text(l))
            .collect();
        for label in [
            "Context & Cost",
            "Tool Calls (1)",
            "Egress",
            "Approval Inbox (0)",
        ] {
            let (_, row) = lines
                .iter()
                .enumerate()
                .find(|(_, l)| l.starts_with(&format!(" ─ {label} ─")))
                .unwrap_or_else(|| panic!("{label}: {lines:#?}"));
            assert_eq!(row.width(), 34, "the rule runs across: {row:?}");
            assert!(row.ends_with('─'), "{row:?}");
        }
        // No blank rows at all: the counts row opens the body.
        let blanks: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.trim().is_empty())
            .map(|(i, _)| i)
            .collect();
        assert!(blanks.is_empty(), "{lines:#?}");
        // The rules are muted, never the accent.
        let rule = column_rule("Tool Calls (1)", 34, ON);
        assert_eq!(rule.style.fg, ON.muted().fg);
        assert_eq!(column_rule("x", 10, OFF).width(), 10);
    }

    #[test]
    fn column_event_rows_carry_their_time_until_the_column_is_narrow() {
        // Fancy glyphs whatever the shell's terminal.
        govrun_tui::glyphs::force(Some(false));
        let mut t = task(TaskState::Running {
            since: std::time::Instant::now(),
        });
        let t0 = Utc::now();
        for e in shell_call(
            t.id,
            t0,
            1200,
            "cargo test",
            VerdictKind::Allow,
            govrun_core::RECORDED_RULE,
        ) {
            t.apply(e);
        }
        let at = stamp_text(t0);
        let row = |w: usize| {
            column_call_rows(&t)
                .iter()
                .flat_map(|r| column_call_lines(r, w, ON))
                .map(|l| text(&l))
                .next()
                .unwrap()
        };
        for w in [34usize, 44] {
            let r = row(w);
            assert!(r.ends_with(&at), "{w}: {r:?}");
            assert_eq!(r.width(), w, "{w}: {r:?}");
            assert!(r.starts_with(" ● bash"), "{w}: {r:?}");
        }
        // Wide: the duration right-aligned before the time.
        let wide = row(60);
        assert!(wide.ends_with(&format!("1.2 s  {at}")), "{wide:?}");
        // Where the target would go, the time goes first (30 columns
        // here); under 30 it never shows. The row still says what ran.
        let r = row(30);
        assert!(!r.contains(&at) && r.contains("test"), "{r:?}");
        for w in [24usize, 29] {
            let r = row(w);
            assert!(!r.contains(&at), "{w}: {r:?}");
            assert!(r.contains("bash"), "{w}: {r:?}");
        }
    }
}
