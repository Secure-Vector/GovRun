//! The governance drawer's timeline: one row per step of a turn, where a
//! step is one model call plus the tool calls it issued.
//!
//! Steps come from the events the pane already receives: a step starts
//! at its model call's first token (or, with no text, at the model call's
//! end), and ends where the next step starts or the turn ends. Tool calls
//! belong to the step in flight when they start.
//!
//! The section's header carries the facts (`4 steps · 12 s · 1 blocked`);
//! the rows follow:
//!
//! ```text
//!        1  ██████████  3 s   ✓ Bash  ✓ Read  ✓ Grep
//!        2  ███████     2 s   ✓ Read  ✕ WebFetch
//!           └ Blocked: unknown website (egress.unknown_host)  [Approve]
//! ```

use std::time::{Duration, Instant};

use govrun_agent::{AskView, ToolCallView};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::pane::{DANGER, MUTED, Pal, SECONDARY, TEXT, WARNING, fit_shown, one_line};

/// The turns the drawer can browse.
pub const KEEP_TURNS: usize = 5;
/// Cells of the longest step's bar.
pub const BAR_CELLS: usize = 10;
/// Tool time's colour: orange, apart from model time (the text tone,
/// white on dark) and from a pending ask's waiting cells (their own
/// glyph, [`WAITING_CELL`], so a terminal that maps both to one colour
/// still tells them apart).
pub const TOOL_TIME: Color = govrun_tui::theme::AMBER;
/// The bar cell of model and tool time.
pub const TIME_CELL: &str = "█";
/// The bar cell of time waiting on a pending ask.
pub const WAITING_CELL: &str = "▒";
/// Columns before the step number, where the width allows.
const INDENT: usize = 6;
/// The duration column's least width; wider durations (`850 ms`,
/// `1.2 min`) widen it for the whole timeline, one gap column kept.
const DUR_COLS: usize = 6;

/// What a slice of a step's time was spent on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Model,
    Tool,
    Waiting,
}

/// One tool call in a step.
#[derive(Debug, Clone, PartialEq)]
pub struct StepTool {
    pub call_id: String,
    pub tool: String,
    pub target: String,
    pub started: Instant,
    pub finished: Option<Instant>,
    /// The loop's verdict word once settled.
    pub verdict: Option<String>,
    pub outcome: String,
    /// It paused for an answer; the gate's reason.
    pub asked: bool,
    pub ask_reason: Option<String>,
    /// What the ask named (`bash · ls`): the command, where the target is
    /// the gate's shape.
    pub subject: String,
}

impl StepTool {
    fn duration(&self, until: Instant) -> Duration {
        self.finished
            .unwrap_or(until)
            .saturating_duration_since(self.started)
    }

    /// Pending an answer: its time is waiting time (the only waiting
    /// colour in a bar).
    fn waits(&self) -> bool {
        self.pending()
    }

    /// Pending an answer now.
    pub fn pending(&self) -> bool {
        self.asked && self.verdict.is_none()
    }
}

/// One step: a model call and the tools it issued.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub start: Instant,
    /// The model call ended (its last token).
    pub model_done: Option<Instant>,
    pub text: bool,
    pub tools: Vec<StepTool>,
    /// The context strategist's lines in this step that changed something
    /// (`compress · … (12 → 3 rows)`), always shown under it.
    pub notes: Vec<String>,
}

impl Step {
    fn starting(start: Instant) -> Step {
        Step {
            start,
            model_done: None,
            text: false,
            tools: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// The step's last event: its model call's end or a tool's finish.
    pub fn last_activity(&self) -> Instant {
        self.tools
            .iter()
            .filter_map(|t| t.finished.or(Some(t.started)))
            .chain(self.model_done)
            .fold(self.start, Instant::max)
    }
}

/// One turn's steps.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnTimeline {
    pub number: u32,
    pub start: Instant,
    pub end: Option<Instant>,
    pub steps: Vec<Step>,
}

impl TurnTimeline {
    /// A turn starting at `start`; its first step (the first model call)
    /// starts with it.
    pub fn new(number: u32, start: Instant) -> TurnTimeline {
        TurnTimeline {
            number,
            start,
            end: None,
            steps: vec![Step::starting(start)],
        }
    }

    fn open_step(&mut self, now: Instant) -> &mut Step {
        if self.steps.is_empty() {
            self.steps.push(Step::starting(now));
        }
        let n = self.steps.len() - 1;
        &mut self.steps[n]
    }

    /// A new model call began: the loop calls the model as soon as the
    /// previous step's last tool settles (the observer has no start
    /// signal of its own), so the new step starts there.
    fn next_step(&mut self, now: Instant) -> &mut Step {
        let start = self
            .steps
            .last()
            .map(|s| s.last_activity().min(now))
            .unwrap_or(now);
        self.steps.push(Step::starting(start));
        self.open_step(now)
    }

    /// True when the step in flight already had its model call answered.
    fn answered(&self) -> bool {
        self.steps.last().is_some_and(|s| s.model_done.is_some())
    }

    /// A token of model text.
    pub fn on_text(&mut self, now: Instant) {
        let step = if self.answered() {
            self.next_step(now)
        } else {
            self.open_step(now)
        };
        step.text = true;
    }

    /// A model call ended.
    pub fn on_model_done(&mut self, now: Instant) {
        let step = if self.answered() {
            self.next_step(now)
        } else {
            self.open_step(now)
        };
        step.model_done = Some(now);
    }

    /// A call started; a second start for the same call id (a re-sent
    /// row) updates the one row instead of adding another.
    pub fn on_tool_started(&mut self, v: &ToolCallView, now: Instant) {
        // A re-sent start lands in the step in flight; an empty id is
        // never a duplicate.
        if let Some(t) = self
            .steps
            .last_mut()
            .filter(|_| !v.call_id.is_empty())
            .and_then(|s| s.tools.iter_mut().rev().find(|t| t.call_id == v.call_id))
        {
            if !v.summary.is_empty() {
                t.target = v.summary.clone();
            }
            return;
        }
        self.open_step(now).tools.push(StepTool {
            call_id: v.call_id.clone(),
            tool: v.tool.clone(),
            target: v.summary.clone(),
            started: now,
            finished: None,
            verdict: None,
            outcome: String::new(),
            asked: false,
            ask_reason: None,
            subject: String::new(),
        });
    }

    pub fn on_tool_finished(
        &mut self,
        v: &ToolCallView,
        outcome: &str,
        verdict: &str,
        now: Instant,
    ) {
        let found = self
            .steps
            .iter_mut()
            .rev()
            .flat_map(|s| s.tools.iter_mut().rev())
            .find(|t| t.call_id == v.call_id);
        let t = match found {
            Some(t) => t,
            None => {
                self.on_tool_started(v, now);
                let s = self.steps.len() - 1;
                self.steps[s].tools.last_mut().expect("just pushed")
            }
        };
        t.finished = Some(now);
        t.verdict = Some(verdict.to_string());
        t.outcome = outcome.to_string();
        if !v.summary.is_empty() {
            t.target = v.summary.clone();
        }
        // Stopped without an ask: the step names the call like an asked
        // one does.
        if t.subject.trim().is_empty()
            && !v.subject.trim().is_empty()
            && (verdict == "blocked" || verdict.starts_with("would"))
        {
            t.subject = v.subject.clone();
        }
    }

    pub fn on_ask(&mut self, a: &AskView) {
        let t = self
            .steps
            .iter_mut()
            .rev()
            .flat_map(|s| s.tools.iter_mut().rev())
            .find(|t| t.verdict.is_none() && (t.call_id == a.ask_id || t.tool == a.tool));
        if let Some(t) = t {
            t.asked = true;
            t.ask_reason = a.reason.clone().filter(|r| !r.is_empty());
            if !a.subject.trim().is_empty() && !govrun_agent::question::is_question(a) {
                t.subject = a.subject.clone();
            }
        }
    }

    /// A strategist line that changed something: kept on the step in
    /// flight.
    pub fn on_note(&mut self, line: &str, now: Instant) {
        self.open_step(now).notes.push(line.to_string());
    }

    pub fn finish(&mut self, now: Instant) {
        self.end = Some(now);
    }

    fn until(&self, now: Instant) -> Instant {
        self.end.unwrap_or(now)
    }

    /// Where step `i` ends: the next step's start; the last one at its
    /// last activity once the turn ended (at the turn's end when a call in
    /// it never finished, so a hang shows its full length), else now.
    pub fn step_end(&self, i: usize, now: Instant) -> Instant {
        match (self.steps.get(i + 1), self.end) {
            (Some(next), _) => next.start,
            (None, Some(end)) if self.steps[i].tools.iter().any(|t| t.finished.is_none()) => end,
            (None, Some(_)) => self.steps[i].last_activity(),
            (None, None) => now,
        }
    }

    pub fn step_duration(&self, i: usize, now: Instant) -> Duration {
        self.step_end(i, now)
            .saturating_duration_since(self.steps[i].start)
    }

    /// Step `i`'s time in call order: the model, then each tool.
    pub fn segments(&self, i: usize, now: Instant) -> Vec<(Kind, Duration)> {
        let s = &self.steps[i];
        let until = self.step_end(i, now);
        let tools: Vec<(Kind, Duration)> = s
            .tools
            .iter()
            .map(|t| {
                (
                    if t.waits() { Kind::Waiting } else { Kind::Tool },
                    t.duration(until),
                )
            })
            .collect();
        let in_tools: Duration = tools.iter().map(|(_, d)| *d).sum();
        let mut out = vec![(
            Kind::Model,
            self.step_duration(i, now).saturating_sub(in_tools),
        )];
        out.extend(tools);
        out
    }

    /// Time in tool calls, waiting included.
    pub fn tool_time(&self, now: Instant) -> Duration {
        (0..self.steps.len())
            .flat_map(|i| self.segments(i, now).into_iter().skip(1))
            .map(|(_, d)| d)
            .sum()
    }

    pub fn wall(&self, now: Instant) -> Duration {
        self.until(now).saturating_duration_since(self.start)
    }

    fn tools(&self) -> impl Iterator<Item = &StepTool> {
        self.steps.iter().flat_map(|s| s.tools.iter())
    }
}

/// `850 ms`, `3 s`, `1.2 min`.
pub fn duration_text(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{} s", (d.as_secs_f64()).round() as u64)
    } else {
        format!("{:.1} min", d.as_secs_f64() / 60.0)
    }
}

/// A tool's name as the timeline shows it.
pub fn display_name(tool: &str) -> String {
    if let Some((server, name)) = govrun_core::ext::mcp_tool_parts(tool) {
        return govrun_core::ext::mcp_label(server, name);
    }
    // A malformed MCP name (`mcp__`) shows as named.
    if tool.starts_with(govrun_core::ext::MCP_TOOL_PREFIX) {
        return govrun_tui::sanitize(tool);
    }
    if let Some(server) = tool.strip_prefix("mcp:").filter(|s| !s.is_empty()) {
        return format!("mcp {server}");
    }
    match tool {
        "fetch" | "web_fetch" | "webfetch" => "WebFetch".to_string(),
        "task" | "agent" | "subagent" => "subagent".to_string(),
        other => {
            let mut c = other.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect(),
                None => String::new(),
            }
        }
    }
}

/// A call's glyph and its colour.
fn glyph(t: &StepTool) -> (&'static str, Color) {
    match t.verdict.as_deref() {
        None if t.asked => ("?", WARNING),
        None => (" ", MUTED),
        Some("blocked") => ("✕", DANGER),
        Some("error") => ("✗", DANGER),
        Some("not run") => ("○", MUTED),
        Some(v) if v.starts_with("would") => ("!", WARNING),
        Some(_) => ("✓", MUTED),
    }
}

/// `blocked by <rule>: <reason>` as (reason, rule).
fn blocked_parts(outcome: &str) -> (String, Option<String>) {
    let first = outcome.lines().next().unwrap_or("").trim();
    match first.strip_prefix("blocked by ") {
        Some(rest) => match rest.split_once(": ") {
            Some((rule, why)) => (why.to_string(), Some(rule.to_string())),
            None => (String::new(), Some(rest.to_string())),
        },
        None => (first.to_string(), None),
    }
}

/// An ask reason `policy rule 2: delete` as (justification, rule).
fn ask_parts(reason: Option<&str>) -> (String, Option<String>) {
    let r = reason.unwrap_or("approval requested");
    match r.split_once(": ") {
        Some((rule, why)) if !rule.is_empty() && rule.len() <= 40 => {
            (why.to_string(), Some(rule.to_string()))
        }
        _ => (r.to_string(), None),
    }
}

/// The sub-row under a step for a call that did not simply pass.
fn sub_row(t: &StepTool) -> Option<(String, Color, &'static str)> {
    let with_rule = |label: &str, why: String, rule: Option<String>| match rule {
        Some(r) if why.is_empty() => format!("{label} ({r})"),
        Some(r) => format!("{label}: {why} ({r})"),
        None if why.is_empty() => label.to_string(),
        None => format!("{label}: {why}"),
    };
    match t.verdict.as_deref() {
        None if t.asked => {
            let (why, rule) = ask_parts(t.ask_reason.as_deref());
            Some((
                with_rule("Ask", why, rule),
                WARNING,
                "  [y approve · n deny]",
            ))
        }
        Some("blocked") => {
            let (why, rule) = blocked_parts(&t.outcome);
            if rule.as_deref() == Some("user") {
                Some(("Denied by you".to_string(), DANGER, ""))
            } else if rule.as_deref() == Some("the safety floor") {
                // Nobody can approve past the floor's Block tier.
                Some((with_rule("Blocked", why, rule), DANGER, ""))
            } else {
                Some((with_rule("Blocked", why, rule), DANGER, "  [Approve]"))
            }
        }
        Some("allow (user)") => Some(("Approved by you".to_string(), MUTED, "")),
        Some("allow (auto)") => Some(("Approved by auto-approve".to_string(), MUTED, "")),
        Some("allow (decision)") => Some(("Approved by the decision model".to_string(), MUTED, "")),
        Some("allow (kept)") => {
            Some(("Approved by you · kept this session".to_string(), MUTED, ""))
        }
        Some(v) if v.starts_with("would") => {
            // The verdict word the gate gave: `Would ask`, `Would block`.
            let word = crate::pane::verdict_word(v, false);
            let label: String = word
                .chars()
                .take(1)
                .flat_map(char::to_uppercase)
                .chain(word.chars().skip(1))
                .collect();
            let (why, rule) = ask_parts(t.ask_reason.as_deref().or(Some("")));
            Some((with_rule(&label, why, rule), WARNING, ""))
        }
        Some("error") => Some((
            format!(
                "Error: {}",
                one_line(t.outcome.lines().next().unwrap_or(""))
            ),
            DANGER,
            "",
        )),
        _ => None,
    }
}

/// Splits `cells` over the segments in proportion, merging neighbours of
/// the same kind. A segment under half a cell gets one cell only if it is
/// the only one of its kind; otherwise it folds into its neighbour.
pub fn bar_cells(segs: &[(Kind, Duration)], cells: usize) -> Vec<Kind> {
    let mut merged: Vec<(Kind, f64)> = Vec::new();
    for (k, d) in segs {
        let s = d.as_secs_f64();
        if s <= 0.0 {
            continue;
        }
        match merged.last_mut() {
            Some((lk, ld)) if lk == k => *ld += s,
            _ => merged.push((*k, s)),
        }
    }
    let total: f64 = merged.iter().map(|(_, d)| d).sum();
    if merged.is_empty() || total <= 0.0 || cells == 0 {
        return vec![Kind::Model; cells];
    }
    let exact: Vec<f64> = merged
        .iter()
        .map(|(_, d)| d / total * cells as f64)
        .collect();
    let mut got: Vec<usize> = exact.iter().map(|e| e.floor() as usize).collect();
    let mut left = cells - got.iter().sum::<usize>();
    let mut order: Vec<usize> = (0..merged.len()).collect();
    order.sort_by(|a, b| {
        (exact[*b] - exact[*b].floor())
            .partial_cmp(&(exact[*a] - exact[*a].floor()))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for i in order {
        if left == 0 {
            break;
        }
        got[i] += 1;
        left -= 1;
    }
    // A kind that would vanish keeps one cell when it is its only segment.
    for i in 0..merged.len() {
        let kind = merged[i].0;
        let alone = merged.iter().filter(|(k, _)| *k == kind).count() == 1;
        if got[i] == 0
            && alone
            && let Some(big) = (0..got.len()).max_by_key(|j| got[*j])
            && got[big] > 1
        {
            got[big] -= 1;
            got[i] = 1;
        }
    }
    merged
        .iter()
        .zip(got)
        .flat_map(|((k, _), n)| std::iter::repeat_n(*k, n))
        .collect()
}

/// How the timeline is drawn.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub pal: Pal,
    /// Glyphs stand in for colours (`NO_COLOR`, 16 colours).
    pub glyphs: bool,
    pub enforced: bool,
}

fn kind_style(k: Kind, look: Look) -> (&'static str, Style) {
    let p = look.pal;
    if look.glyphs {
        let g = match k {
            Kind::Model => "█",
            Kind::Tool => "▓",
            Kind::Waiting => "░",
        };
        return (g, Style::default());
    }
    match k {
        Kind::Model => (TIME_CELL, p.fg(TEXT)),
        Kind::Tool => (TIME_CELL, p.fg(TOOL_TIME)),
        Kind::Waiting => (WAITING_CELL, p.fg(WARNING)),
    }
}

/// The colour legend under the steps, each swatch in its colour (the
/// glyph path needs none: its cells differ by shape).
fn legend(indent: usize, look: Look) -> Line<'static> {
    let p = look.pal;
    let mut v = vec![Span::raw(" ".repeat(indent))];
    for (k, word) in [
        (Kind::Model, " model  "),
        (Kind::Tool, " tools  "),
        (Kind::Waiting, " waiting"),
    ] {
        let (g, st) = kind_style(k, look);
        v.push(Span::styled(g, st));
        v.push(Span::styled(word, p.fg(MUTED)));
    }
    Line::from(v)
}

/// The TIMELINE header's facts: `4 steps · 12 s · 1 blocked` (`12 s so
/// far` while the turn runs), with what would block, what waits and
/// `turn 3 of 5` while browsing.
pub fn facts(
    tl: &TurnTimeline,
    now: Instant,
    enforced: bool,
    browsing: Option<(usize, usize)>,
) -> String {
    let wall = tl.wall(now);
    let n = tl.steps.len();
    let mut parts = vec![
        format!("{n} {}", if n == 1 { "step" } else { "steps" }),
        if tl.end.is_some() {
            duration_text(wall)
        } else {
            format!("{} so far", duration_text(wall))
        },
    ];
    let blocked = tl
        .tools()
        .filter(|t| t.verdict.as_deref() == Some("blocked"))
        .count();
    // Each `would …` by the word the gate gave it, in first-seen order.
    let mut would: Vec<(String, usize)> = Vec::new();
    for v in tl.tools().filter_map(|t| t.verdict.as_deref()) {
        if !v.starts_with("would") {
            continue;
        }
        let word = crate::pane::verdict_word(v, enforced);
        match would.iter_mut().find(|(w, _)| *w == word) {
            Some(c) => c.1 += 1,
            None => would.push((word, 1)),
        }
    }
    let waiting = tl.tools().filter(|t| t.pending()).count();
    if blocked > 0 {
        parts.push(format!("{blocked} blocked"));
    }
    if !enforced {
        parts.extend(would.iter().map(|(w, n)| format!("{n} {w}")));
    }
    if waiting > 0 {
        parts.push(format!("{waiting} waiting"));
    }
    if let Some((at, of)) = browsing {
        parts.push(format!("turn {at} of {of}"));
    }
    parts.join(" · ")
}

/// What the drawer asks the timeline to show.
pub struct View<'a> {
    pub tl: &'a TurnTimeline,
    pub now: Instant,
    pub selected: Option<usize>,
    pub expanded: &'a [usize],
    pub browsing: Option<(usize, usize)>,
}

/// The timeline's lines for `width` columns and the step each line
/// belongs to.
pub fn lines(v: &View, width: usize, look: Look) -> (Vec<Line<'static>>, Vec<Option<usize>>) {
    let p = look.pal;
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut owner: Vec<Option<usize>> = Vec::new();
    let tl = v.tl;
    if tl.steps.is_empty() {
        out.push(Line::styled("no steps yet", p.fg(MUTED)));
        owner.push(None);
        return (out, owner);
    }

    let dur_cols = (0..tl.steps.len())
        .map(|i| duration_text(tl.step_duration(i, v.now)).width() + 1)
        .max()
        .unwrap_or(0)
        .max(DUR_COLS);
    let indent = if width >= INDENT + 2 + 2 + BAR_CELLS + 2 + dur_cols + 24 {
        INDENT
    } else {
        0
    };
    let bar_x = indent + 2 + 2;
    let tools_x = bar_x + BAR_CELLS + 2 + dur_cols;
    let longest = (0..tl.steps.len())
        .map(|i| tl.step_duration(i, v.now))
        .max()
        .unwrap_or_default();
    for (i, step) in tl.steps.iter().enumerate() {
        let d = tl.step_duration(i, v.now);
        let cells = if longest.is_zero() {
            1
        } else {
            ((d.as_secs_f64() / longest.as_secs_f64() * BAR_CELLS as f64).round() as usize)
                .clamp(1, BAR_CELLS)
        };
        let kinds = bar_cells(&tl.segments(i, v.now), cells);
        let selected = v.selected == Some(i);
        let mut spans: Vec<Span<'static>> = Vec::new();
        // `▾` on a selected step that is open.
        let lead = if selected && indent >= 2 {
            let g = if v.expanded.contains(&i) {
                "▾"
            } else {
                "▸"
            };
            format!("{}{g} ", " ".repeat(indent - 2))
        } else {
            " ".repeat(indent)
        };
        spans.push(Span::styled(lead, p.fg(TEXT)));
        spans.push(Span::styled(
            format!("{:>2}", i + 1),
            if selected { p.fg(TEXT) } else { p.fg(MUTED) },
        ));
        spans.push(Span::raw("  "));
        for k in &kinds {
            let (g, st) = kind_style(*k, look);
            spans.push(Span::styled(g, st));
        }
        spans.push(Span::raw(" ".repeat(BAR_CELLS - kinds.len() + 2)));
        spans.push(Span::styled(
            format!("{:<dur_cols$}", duration_text(d)),
            p.fg(SECONDARY),
        ));
        // Tools in call order, wrapping under the first tool.
        let mut items: Vec<Vec<Span<'static>>> = step
            .tools
            .iter()
            .map(|t| {
                let (g, c) = glyph(t);
                vec![
                    Span::styled(g, p.fg(c)),
                    Span::styled(
                        format!(" {}", crate::pane::shown(&display_name(&t.tool))),
                        p.fg(TEXT),
                    ),
                ]
            })
            .collect();
        if step.tools.is_empty() {
            let (g, word) = if step.model_done.is_none() && !step.text {
                (" ", " thinking")
            } else {
                ("✎", " text")
            };
            items.push(vec![
                Span::styled(g, p.fg(MUTED)),
                Span::styled(word, p.fg(MUTED)),
            ]);
        }
        let mut x = tools_x;
        let mut first = true;
        for item in items {
            let w: usize = item.iter().map(|s| s.content.width()).sum();
            let gap = if first { 0 } else { 2 };
            if !first && x + gap + w > width {
                out.push(Line::from(std::mem::take(&mut spans)));
                owner.push(Some(i));
                spans.push(Span::raw(" ".repeat(tools_x)));
                x = tools_x;
            } else if !first {
                spans.push(Span::raw("  "));
                x += 2;
            }
            spans.extend(item);
            x += w;
            first = false;
        }
        out.push(Line::from(spans));
        owner.push(Some(i));
        for t in &step.tools {
            if let Some((text, c, tail)) = sub_row(t) {
                let text = crate::pane::shown(&text);
                // Narrow: the reason keeps its room, the key hint goes.
                let tail = if bar_x + 2 + text.width() + tail.width() > width {
                    ""
                } else {
                    tail
                };
                let room = width.saturating_sub(bar_x + 2 + tail.width());
                let mut sub = vec![
                    Span::raw(" ".repeat(bar_x)),
                    Span::styled("└ ", p.fg(MUTED)),
                    Span::styled(fit_shown(&text, room), p.fg(c)),
                ];
                if !tail.is_empty() {
                    sub.push(Span::styled(tail, p.fg(MUTED)));
                }
                out.push(Line::from(sub));
                owner.push(Some(i));
            }
        }
        // The strategist's lines: here always, in the transcript only with
        // their calls open.
        for n in &step.notes {
            let text = crate::pane::shown(n);
            let room = width.saturating_sub(bar_x + 2);
            out.push(Line::from(vec![
                Span::raw(" ".repeat(bar_x)),
                Span::styled("└ ", p.fg(MUTED)),
                Span::styled(fit_shown(&text, room), p.fg(MUTED)),
            ]));
            owner.push(Some(i));
        }
        if v.expanded.contains(&i) {
            let until = tl.step_end(i, v.now);
            for t in &step.tools {
                let word = match t.verdict.as_deref() {
                    None if t.pending() => "waiting for you".to_string(),
                    None => "running".to_string(),
                    Some(w) => crate::pane::verdict_word(w, look.enforced),
                };
                // The same subject as the transcript's row: the command,
                // never a call's JSON input.
                let (target, _) = crate::pane::tool_subject(&crate::pane::ToolRow {
                    call_id: t.call_id.clone(),
                    tool: t.tool.clone(),
                    summary: one_line(&t.target),
                    verdict: t.verdict.clone(),
                    outcome: t.outcome.clone(),
                    expanded: false,
                    bytes: 0,
                    subject: t.subject.clone(),
                    asked: t.asked,
                    scored: false,
                    waiting: t.pending(),
                    started: None,
                    took: None,
                    change: None,
                    image: false,
                });
                let text = format!(
                    "{} · {target} · {word} · {}",
                    t.tool,
                    duration_text(t.duration(until))
                );
                out.push(Line::styled(
                    format!(
                        "{}{}",
                        " ".repeat(bar_x + 2),
                        fit_shown(&text, width.saturating_sub(bar_x + 2))
                    ),
                    p.fg(SECONDARY),
                ));
                owner.push(Some(i));
            }
            if step.tools.is_empty() {
                out.push(Line::styled(
                    format!("{}model text only", " ".repeat(bar_x + 2)),
                    p.fg(MUTED),
                ));
                owner.push(Some(i));
            }
        }
    }
    if !look.glyphs {
        out.push(legend(indent, look));
        owner.push(None);
    }
    (out, owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observer::{PaneEvent, Totals};
    use crate::pane::{PaneInfo, PaneState};
    use crossterm::event::{KeyCode, KeyEvent};
    use govrun_agent::StatusLine;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::widgets::Paragraph;

    fn info() -> PaneInfo {
        PaneInfo {
            model: "claude-sonnet-5".into(),
            enforced: true,
            standalone: true,
            session: "s".into(),
            color: true,
            mascot: false,
            animate: false,
            shift_enter: true,
            mascot_mode: govrun_mascot::ColorMode::TrueColor,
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

    fn call(id: &str, tool: &str) -> ToolCallView {
        ToolCallView {
            result: None,
            call_id: id.into(),
            tool: tool.into(),
            summary: format!("{tool} target"),
            bytes_returned: 0,
            subject: String::new(),
            change: None,
            image: false,
            shown: None,
        }
    }

    fn at(t0: Instant, secs: f64) -> Instant {
        t0 + Duration::from_secs_f64(secs)
    }

    /// Runs a tool from `a` to `b` seconds.
    #[allow(clippy::too_many_arguments)]
    fn tool(
        s: &mut PaneState,
        t0: Instant,
        id: &str,
        name: &str,
        a: f64,
        b: f64,
        verdict: &str,
        outcome: &str,
    ) {
        s.apply_at(PaneEvent::ToolStarted(call(id, name)), at(t0, a));
        s.apply_at(
            PaneEvent::ToolFinished {
                call: call(id, name),
                summary: outcome.into(),
                verdict: verdict.into(),
            },
            at(t0, b),
        );
    }

    fn model(s: &mut PaneState, t0: Instant, first: f64, done: f64) {
        s.apply_at(PaneEvent::Text("…".into()), at(t0, first));
        s.apply_at(PaneEvent::Status(StatusLine::default()), at(t0, done));
    }

    /// The worked example: four model calls, one blocked WebFetch.
    fn example() -> (PaneState, Instant) {
        let t0 = Instant::now();
        let mut s = PaneState::new(info());
        s.begin_turn_at("fix it", t0);
        // Step 1 starts with the turn; each later step where the one
        // before it settled.
        model(&mut s, t0, 1.0, 1.5);
        tool(&mut s, t0, "a", "bash", 1.5, 2.0, "allow", "ok");
        tool(&mut s, t0, "b", "read", 2.0, 2.5, "allow", "ok");
        tool(&mut s, t0, "c", "grep", 2.5, 3.0, "allow", "ok");
        model(&mut s, t0, 3.3, 3.6);
        tool(&mut s, t0, "d", "read", 3.6, 4.0, "allow", "ok");
        tool(
            &mut s,
            t0,
            "e",
            "fetch",
            4.0,
            5.0,
            "blocked",
            "blocked by egress.unknown_host: unknown website",
        );
        model(&mut s, t0, 5.3, 5.6);
        tool(&mut s, t0, "f", "edit", 5.6, 5.9, "allow", "ok");
        tool(&mut s, t0, "g", "bash", 5.9, 6.2, "allow", "ok");
        model(&mut s, t0, 6.5, 6.8);
        tool(&mut s, t0, "h", "edit", 6.8, 7.4, "allow", "ok");
        tool(&mut s, t0, "i", "bash", 7.4, 8.0, "allow", "ok");
        s.apply_at(
            PaneEvent::TurnDone {
                stop: "end_turn".into(),
                totals: Totals::default(),
            },
            at(t0, 12.0),
        );
        (s, t0)
    }

    fn render(s: &PaneState, glyphs: bool, width: u16) -> (Buffer, Vec<Option<usize>>) {
        let (tl, browsing) = s.shown_turn().unwrap();
        let (lines, owner) = lines(
            &View {
                tl,
                now: s.now(),
                selected: s.tl_sel,
                expanded: &s.tl_open,
                browsing,
            },
            width as usize,
            Look {
                pal: Pal(!glyphs),
                glyphs,
                enforced: s.info.enforced,
            },
        );
        let h = lines.len() as u16;
        let mut t = Terminal::new(TestBackend::new(width, h)).unwrap();
        t.draw(|f| f.render_widget(Paragraph::new(lines.clone()), f.area()))
            .unwrap();
        (t.backend().buffer().clone(), owner)
    }

    fn text(b: &Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn the_owners_example_renders_exactly() {
        let (s, _) = example();
        let (b, _) = render(&s, false, 72);
        let (tl, _) = s.shown_turn().unwrap();
        assert_eq!(facts(tl, s.now(), true, None), "4 steps · 12 s · 1 blocked");
        assert_eq!(
            text(&b),
            vec![
                "       1  ██████████  3 s   ✓ Bash  ✓ Read  ✓ Grep",
                "       2  ███████     2 s   ✓ Read  ✕ WebFetch",
                "          └ Blocked: unknown website (egress.unknown_host)  [Approve]",
                "       3  ████        1 s   ✓ Edit  ✓ Bash",
                "       4  ██████      2 s   ✓ Edit  ✓ Bash",
                "      █ model  █ tools  ▒ waiting",
            ]
        );
    }

    #[test]
    fn bars_are_coloured_by_time_kind_per_cell() {
        let (s, _) = example();
        let (b, _) = render(&s, false, 72);
        let fg = |x: u16, y: u16| b[(x, y)].fg;
        let row = |y: u16| (10..20).map(|x| fg(x, y)).collect::<Vec<_>>();
        let (m, t, w) = (TEXT, TOOL_TIME, WARNING);
        // Model white, tools orange: never one colour.
        assert_ne!(m, t);
        // Two segments, model then tools; a blocked call is tool time.
        assert_eq!(row(0)[..10], [m, m, m, m, m, t, t, t, t, t]);
        assert_eq!(row(1)[..7], [m, m, t, t, t, t, t]);
        assert_eq!(row(3)[..4], [m, m, t, t]);
        assert_eq!(row(4)[..6], [m, m, t, t, t, t]);
        // Glyphs: ✓ muted, ✕ red.
        assert_eq!(fg(28, 0), MUTED);
        assert_eq!(fg(36, 1), DANGER);
        // Only a pending ask takes the waiting colour.
        let (mut s, t0) = example();
        s.begin_turn_at("again", at(t0, 20.0));
        model(&mut s, t0, 20.1, 20.5);
        s.apply_at(PaneEvent::ToolStarted(call("q", "bash")), at(t0, 20.5));
        s.apply_at(
            PaneEvent::Ask(AskView {
                ask_id: "q".into(),
                subject: String::new(),
                tool: "bash".into(),
                summary: "rm".into(),
                reason: None,
                decision: None,
            }),
            at(t0, 20.6),
        );
        s.now_override = Some(at(t0, 30.0));
        let (b, _) = render(&s, false, 72);
        assert!((10..20).any(|x| b[(x, 0)].fg == w), "the pending ask waits");
        // The waiting cells have their own glyph too, so a terminal that
        // maps orange and the ask colour to one index still tells them
        // apart; model and tool cells stay full blocks.
        assert!(
            (10..20).any(|x| b[(x, 0)].fg == w && b[(x, 0)].symbol() == WAITING_CELL),
            "waiting is ▒"
        );
        assert!(
            (10..20)
                .filter(|&x| b[(x, 0)].fg != w && b[(x, 0)].symbol() != " ")
                .all(|x| b[(x, 0)].symbol() == TIME_CELL)
        );
        // The legend names each colour with its swatch.
        let last = (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol())
                    .collect::<String>()
            })
            .next_back()
            .unwrap();
        assert_eq!(last.trim_end(), "      █ model  █ tools  ▒ waiting");
    }

    #[test]
    fn no_colour_uses_glyphs_for_the_kinds() {
        let (s, _) = example();
        let (b, _) = render(&s, true, 72);
        let t = text(&b);
        assert!(t[0].contains("█████▓▓▓▓▓  3 s"), "{:?}", t[0]);
        assert!(t[1].contains("██▓▓▓▓▓     2 s"), "{:?}", t[1]);
        assert!(!t.iter().any(|l| l.contains("waiting")), "no legend");
    }

    #[test]
    fn a_malformed_mcp_name_shows_as_named() {
        assert_eq!(display_name("mcp__github__issues"), "mcp github · issues");
        assert_eq!(display_name("mcp__"), "mcp__");
        assert_eq!(display_name("mcp____x"), "mcp____x");
    }

    #[test]
    fn glyph_per_verdict_and_sub_rows() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info());
        s.info.enforced = false;
        s.begin_turn_at("go", t0);
        model(&mut s, t0, 0.1, 0.5);
        tool(&mut s, t0, "a", "bash", 0.5, 0.6, "allow", "ok");
        tool(&mut s, t0, "b", "write", 0.6, 0.7, "would deny", "ok");
        tool(
            &mut s,
            t0,
            "c",
            "mcp__github__issues",
            0.7,
            0.8,
            "allow (user)",
            "ok",
        );
        tool(
            &mut s,
            t0,
            "d",
            "task",
            0.8,
            0.9,
            "blocked",
            "blocked by user: denied",
        );
        s.apply_at(PaneEvent::ToolStarted(call("e", "bash")), at(t0, 0.9));
        s.apply_at(
            PaneEvent::Ask(AskView {
                ask_id: "e".into(),
                subject: String::new(),
                tool: "bash".into(),
                summary: "rm -rf build".into(),
                reason: Some("policy rule 2: deletes files".into()),
                decision: None,
            }),
            at(t0, 0.95),
        );
        s.now_override = Some(at(t0, 2.0));
        let (b, _) = render(&s, false, 100);
        let t = text(&b);
        let all = t.join("\n");
        let (tl, _) = s.shown_turn().unwrap();
        let head = facts(tl, s.now(), false, None);
        assert!(head.starts_with("1 step · 2 s so far · "), "{head:?}");
        assert!(head.contains("1 blocked"), "{head:?}");
        assert!(
            head.contains("1 would block") && head.contains("1 waiting"),
            "{head:?}"
        );
        assert!(
            t[0].contains("✓ Bash  ! Write  ✓ mcp github · issues  ✕ subagent  ? Bash"),
            "{all}"
        );
        for sub in [
            "└ Would block",
            "└ Approved by you",
            "└ Denied by you",
            "└ Ask: deletes files (policy rule 2)  [y approve · n deny]",
        ] {
            assert!(all.contains(sub), "{sub}: {all}");
        }
        assert_eq!(duration_text(Duration::from_millis(850)), "850 ms");
        assert_eq!(duration_text(Duration::from_secs(72)), "1.2 min");
    }

    #[test]
    fn sub_rows_redact_secrets_and_replace_bidi_overrides() {
        let key = "AKIAFAKEFAKEFAKEFAKE";
        let t0 = Instant::now();
        let mut s = PaneState::new(info());
        s.begin_turn_at("go", t0);
        model(&mut s, t0, 0.1, 0.5);
        tool(
            &mut s,
            t0,
            "a",
            "bash",
            0.5,
            0.6,
            "blocked",
            &format!("blocked by rule 2: uses {key} \u{202e}exe.txt"),
        );
        tool(
            &mut s,
            t0,
            "b",
            "bash",
            0.6,
            0.7,
            "error",
            &format!("failed with {key}\u{202e}"),
        );
        s.apply_at(PaneEvent::ToolStarted(call("c", "bash")), at(t0, 0.8));
        s.apply_at(
            PaneEvent::Ask(AskView {
                ask_id: "c".into(),
                subject: String::new(),
                tool: "bash".into(),
                summary: "rm -rf build".into(),
                reason: Some(format!("rule 3: sends {key} \u{202e}out")),
                decision: None,
            }),
            at(t0, 0.9),
        );
        s.now_override = Some(at(t0, 2.0));
        s.tl_open = vec![0];
        let (tl, browsing) = s.shown_turn().unwrap();
        let (l, _) = lines(
            &View {
                tl,
                now: s.now(),
                selected: None,
                expanded: &s.tl_open,
                browsing,
            },
            200,
            Look {
                pal: Pal(false),
                glyphs: true,
                enforced: true,
            },
        );
        let t: Vec<String> = l
            .iter()
            .map(|x| x.spans.iter().map(|s| s.content.to_string()).collect())
            .collect();
        let all = t.join("\n");
        assert!(!all.contains(key), "{all}");
        assert!(!all.contains('\u{202e}'), "{all:?}");
        for sub in [
            "└ Blocked: uses [redacted:aws]",
            "└ Error: failed with [redacted:aws]",
            "└ Ask: sends [redacted:aws]",
        ] {
            assert!(all.contains(sub), "{sub}: {all}");
        }
    }

    #[test]
    fn a_long_step_wraps_under_its_first_tool_on_80_columns() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info());
        s.begin_turn_at("go", t0);
        model(&mut s, t0, 0.1, 0.5);
        for (i, name) in [
            "read", "grep", "glob", "read", "edit", "bash", "fetch", "write", "bash",
        ]
        .iter()
        .enumerate()
        {
            let a = 0.5 + i as f64 * 0.1;
            tool(
                &mut s,
                t0,
                &format!("c{i}"),
                name,
                a,
                a + 0.1,
                "allow",
                "ok",
            );
        }
        // The drawer over the transcript at 80 columns: 72 inside.
        let (b, owner) = render(&s, false, 72);
        let t = text(&b);
        assert!(t.iter().all(|l| l.chars().count() <= 72));
        assert!(t[0].starts_with("       1  "), "{:?}", t[0]);
        let cont = &t[1];
        assert_eq!(
            cont.chars().take_while(|c| *c == ' ').count(),
            28,
            "{cont:?}"
        );
        assert!(cont.trim_start().starts_with('✓'), "{cont:?}");
        assert_eq!(owner[1], Some(0));
        // A text-only step.
        model(&mut s, t0, 2.0, 2.4);
        let (b, _) = render(&s, false, 72);
        assert!(text(&b).iter().any(|l| l.ends_with("✎ text")));
    }

    #[test]
    fn enter_expands_a_step_and_left_right_browse_turns() {
        let (mut s, _) = example();
        s.drawer = true;
        s.drawer_focus = true;
        s.toggle_sec(crate::pane::Sec::Timeline);
        // TOOL CALLS, TIMELINE, then the steps.
        for _ in 0..4 {
            s.on_key(KeyEvent::from(KeyCode::Down));
        }
        assert_eq!(s.tl_sel, Some(1));
        s.on_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(s.tl_open, vec![1]);
        let (b, _) = render(&s, false, 72);
        let t = text(&b);
        let two = t
            .iter()
            .position(|l| l.contains("▾  2"))
            .expect("selected step, open: ▾");
        assert!(!t.iter().any(|l| l.contains("▸  2")), "{t:#?}");
        assert!(
            t[two + 2].contains("read · target · allowed · 400 ms"),
            "{t:#?}"
        );
        assert!(
            t[two + 3].contains("fetch · target · blocked · 1 s"),
            "{t:#?}"
        );
        s.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(s.tl_open.is_empty());
        // `[Approve]` under the blocked WebFetch says where to approve.
        s.on_key(KeyEvent::from(KeyCode::Char('y')));
        assert_eq!(s.hint.as_deref(), Some(crate::pane::APPROVE_BLOCKED));
        assert!(s.drawer && s.input.is_empty());
        // Two more turns; Left goes back, the header says where.
        for n in 0..2 {
            let t0 = Instant::now();
            s.begin_turn_at(&format!("again {n}"), t0);
            model(&mut s, t0, 0.2, 0.4);
        }
        assert_eq!(s.timeline.len(), 3);
        s.on_key(KeyEvent::from(KeyCode::Left));
        s.on_key(KeyEvent::from(KeyCode::Left));
        let head = |s: &PaneState| {
            let (tl, browsing) = s.shown_turn().unwrap();
            facts(tl, s.now(), true, browsing)
        };
        assert!(head(&s).contains("turn 1 of 3"), "{:?}", head(&s));
        assert!(head(&s).starts_with("4 steps · 12 s"), "{:?}", head(&s));
        s.on_key(KeyEvent::from(KeyCode::Right));
        s.on_key(KeyEvent::from(KeyCode::Right));
        assert!(!head(&s).contains("turn "), "{:?}", head(&s));
        // At most five turns are kept.
        for n in 0..6 {
            s.begin_turn_at(&format!("more {n}"), Instant::now());
        }
        assert_eq!(s.timeline.len(), KEEP_TURNS);
    }

    #[test]
    fn bar_cells_fold_a_sliver_unless_it_is_alone() {
        let d = Duration::from_secs_f64;
        let cells = bar_cells(&[(Kind::Model, d(9.9)), (Kind::Tool, d(0.1))], 10);
        assert_eq!(cells.iter().filter(|k| **k == Kind::Tool).count(), 1);
        assert_eq!(cells.len(), 10);
        assert_eq!(bar_cells(&[(Kind::Model, d(1.0))], 3), vec![Kind::Model; 3]);
    }

    #[test]
    fn steps_read_their_own_durations_from_stamped_events() {
        let (s, t0) = example();
        let (tl, _) = s.shown_turn().unwrap();
        let secs: Vec<String> = (0..tl.steps.len())
            .map(|i| duration_text(tl.step_duration(i, at(t0, 12.0))))
            .collect();
        assert_eq!(secs, ["3 s", "2 s", "1 s", "2 s"]);
        assert_eq!(tl.steps[0].start, t0, "step 1 starts with the turn");
        // Events are stamped when sent, not when the pane reads them.
        let (tx, rx) = crate::observer::channel();
        assert!(tx.send(PaneEvent::Idle));
        std::thread::sleep(Duration::from_millis(20));
        assert!(tx.send(PaneEvent::Idle));
        let (a, _) = rx.recv().unwrap();
        let (b, _) = rx.recv().unwrap();
        assert!(b.duration_since(a) >= Duration::from_millis(20));
    }

    #[test]
    fn wide_durations_keep_a_gap_and_align() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info());
        s.begin_turn_at("go", t0);
        model(&mut s, t0, 0.1, 0.85);
        tool(&mut s, t0, "a", "bash", 0.85, 72.0, "allow", "ok");
        model(&mut s, t0, 72.1, 72.2);
        s.apply_at(
            PaneEvent::TurnDone {
                stop: "end_turn".into(),
                totals: Totals::default(),
            },
            at(t0, 72.3),
        );
        let (b, _) = render(&s, false, 72);
        let t = text(&b);
        let r1 = t.iter().find(|l| l.contains("✓ Bash")).expect("step 1");
        let r2 = t.iter().find(|l| l.contains("✎")).expect("step 2");
        assert!(r2.contains(" ms "), "{r2:?}");
        assert!(
            r1.contains("1.2 min ✓ Bash") || r1.contains("1.2 min  ✓ Bash"),
            "{r1:?}"
        );
        let col = |r: &str, c: char| r.chars().position(|x| x == c);
        assert_eq!(col(r1, '✓'), col(r2, '✎'), "{t:#?}");
    }

    #[test]
    fn a_call_that_never_finished_counts_to_the_turn_end_once() {
        let t0 = Instant::now();
        let mut s = PaneState::new(info());
        s.begin_turn_at("go", t0);
        model(&mut s, t0, 0.1, 0.5);
        s.apply_at(PaneEvent::ToolStarted(call("h", "bash")), at(t0, 0.5));
        // The same call reported twice stays one row.
        s.apply_at(PaneEvent::ToolStarted(call("h", "bash")), at(t0, 0.6));
        s.apply_at(
            PaneEvent::TurnDone {
                stop: "interrupted".into(),
                totals: Totals::default(),
            },
            at(t0, 30.5),
        );
        let (tl, _) = s.shown_turn().unwrap();
        assert_eq!(tl.steps[0].tools.len(), 1);
        assert_eq!(duration_text(tl.step_duration(0, at(t0, 31.0))), "31 s");
        let segs = tl.segments(0, at(t0, 31.0));
        assert_eq!(duration_text(segs[1].1), "30 s", "the hang shows");
    }
}
