//! What the CLI prints about a recorded agent: its spend, its call count
//! in the mode's words, `govrun summary` and the launcher's exit lines.
//! One rule for `summary`, `agents` and the exit lines:
//!
//! - spend: [`govrun_core::money::usd_text_f64`], never `n/a` (an agent
//!   that spent nothing, or was interrupted before its first priced call,
//!   reads `$0.00`, what it spent so far);
//! - observed: `N recorded`; enforced: `N checked · M blocked`;
//! - `summary` lists the verdicts behind the count, one per call.

use std::collections::HashSet;

use govrun_core::{EngineId, Event, EventKind, Severity};
use govrun_tui::{SHELL_TOOLS, sanitize, zone_text};

const RESET: &str = govrun_tui::theme::SGR_RESET;
const HEADING: &str = govrun_tui::theme::SGR_HEADING;
const RED: &str = govrun_tui::theme::SGR_BLOCK;
const AMBER: &str = govrun_tui::theme::SGR_ASK;
const GREEN: &str = govrun_tui::theme::SGR_ALLOW;
const BOLD_RED: &str = govrun_tui::theme::SGR_BLOCK_BOLD;

/// `text` in `sgr` when `color` is on and `n` is not zero.
fn paint_if(text: &str, sgr: &str, color: bool, n: usize) -> String {
    if color && n > 0 {
        format!("{sgr}{text}{RESET}")
    } else {
        text.to_string()
    }
}

/// What the agent spent, in dollars: its priced model calls, or the
/// finish record's total when that is larger (the native harness writes
/// the session's cost there). Negative and non-finite amounts count as
/// nothing.
pub fn spend_usd(events: &[Event]) -> f64 {
    let ok = |c: f64| if c.is_finite() && c > 0.0 { c } else { 0.0 };
    let mut calls = 0.0;
    let mut finished: f64 = 0.0;
    for e in events {
        match &e.kind {
            // A decision call is spend beside the model calls.
            EventKind::ModelCall { cost_usd, .. } | EventKind::Decision { cost_usd, .. } => {
                calls += ok(*cost_usd)
            }
            EventKind::TaskFinished { cost_usd, .. } => finished = finished.max(ok(*cost_usd)),
            _ => {}
        }
    }
    finished.max(calls)
}

/// [`spend_usd`] as the one spend text every screen uses.
pub fn spend_text(events: &[Event]) -> String {
    let text = govrun_core::money::usd_text_f64(spend_usd(events));
    // A call whose provider sent no usage is priced at zero: say so.
    if events
        .iter()
        .any(|e| matches!(e.kind, EventKind::UsageMissing { .. }))
    {
        format!("{text} · cost unknown")
    } else {
        text
    }
}

/// The call count in the zone's words: `N recorded` when observed,
/// `N checked · M blocked` when enforced; one per tool call (see
/// [`govrun_core::calls`]).
pub fn counts_text(events: &[Event], zone: &str) -> String {
    let calls = govrun_core::calls(events);
    let n = calls.len();
    if zone == "observed" {
        format!("{n} recorded")
    } else {
        // The deny that closes an ask because the turn was stopped
        // (`reason: interrupted`) is no block: the call was not run.
        let interrupted = events
            .iter()
            .filter(|e| {
                matches!(
                    &e.kind,
                    EventKind::Verdict {
                        verdict: govrun_core::VerdictKind::Deny,
                        reason: Some(r),
                        ..
                    } if r == govrun_core::INTERRUPTED_REASON
                )
            })
            .count();
        let blocked = calls
            .iter()
            .filter(|c| c.word == "block")
            .count()
            .saturating_sub(interrupted);
        format!("{n} checked · {blocked} blocked")
    }
}

/// The verdicts behind [`counts_text`], one per call, in a fixed order:
/// `allow`, `recorded` (observed, no rule decided it: the audit's explicit
/// row), `block`, `ask`, `unchecked` (the app's rules did not load), `no
/// verdict` (an older record: it ran and nothing decided it), `running`.
pub fn verdict_counts(events: &[Event]) -> Vec<(&'static str, usize)> {
    let calls = govrun_core::calls(events);
    let order = [
        ("allow", "allow"),
        ("recorded", "recorded"),
        ("block", "block"),
        ("ask", "ask"),
        ("unchecked", "unchecked"),
        ("none", "no verdict"),
        ("running", "running"),
    ];
    order
        .iter()
        .map(|(word, label)| (*label, calls.iter().filter(|c| c.word == *word).count()))
        .filter(|(_, n)| *n > 0)
        .collect()
}

fn verdicts_line(events: &[Event], color: bool) -> String {
    let counts = verdict_counts(events);
    if counts.is_empty() {
        return "  verdicts: none".to_string();
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(label, n)| {
            let sgr = match *label {
                "allow" => GREEN,
                "block" => RED,
                "ask" | "unchecked" => AMBER,
                _ => "",
            };
            paint_if(&format!("{label} {n}"), sgr, color && !sgr.is_empty(), *n)
        })
        .collect();
    format!("  verdicts: {}", parts.join(" · "))
}

/// One safety floor hit as the audit records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloorHit {
    /// `blocked`, `asked`, or `flagged` (an Ask-tier hit on a command the
    /// user ran: nobody was asked).
    pub word: &'static str,
    pub tier: govrun_govern::floor::Tier,
    pub category: govrun_govern::floor::Category,
    pub reason: String,
}

/// The safety floor's hits, oldest first, from each floor `Flag` row
/// ([`govrun_govern::floor_flag_word`]).
pub fn floor_hits(events: &[Event]) -> Vec<FloorHit> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == govrun_govern::FLOOR_RULE => {
                govrun_govern::floor_flag_word(what).map(|(word, category, reason)| FloorHit {
                    word,
                    tier: category.tier(),
                    category,
                    reason,
                })
            }
            _ => None,
        })
        .collect()
}

/// `(blocked, asked, flagged)`: the floor's hits by their row word.
pub fn floor_counts(events: &[Event]) -> (usize, usize, usize) {
    let hits = floor_hits(events);
    let n = |w: &str| hits.iter().filter(|h| h.word == w).count();
    (n("blocked"), n("asked"), n("flagged"))
}

/// `govrun flags`' floor rows under the table, one per hit, with its
/// category and tier: `floor · secret-exfiltration · block tier · <why>`
/// (`… · ask tier · flagged · <why>` for a command the user ran).
/// Empty when the floor never fired.
pub fn floor_lines(events: &[Event]) -> Vec<String> {
    floor_hits(events)
        .into_iter()
        .map(|h| {
            let mut l = format!("floor · {} · {} tier", h.category.name(), h.tier.name());
            if h.word == "flagged" {
                l.push_str(" · flagged");
            }
            if !h.reason.is_empty() {
                l.push_str(" · ");
                l.push_str(&sanitize(&h.reason));
            }
            l
        })
        .collect()
}

/// Auto-approve as `summary` says it: `auto-approve: on · N
/// auto-approved` once the agent ran with it on or it answered an ask;
/// `None` otherwise.
pub fn auto_line(events: &[Event]) -> Option<String> {
    let mut on = false;
    let mut seen = false;
    let mut answered = 0usize;
    for e in events {
        match &e.kind {
            EventKind::Flag { rule, what, .. } if rule == govrun_govern::AUTO_APPROVE_RULE => {
                seen = true;
                on = what == "on";
            }
            EventKind::AskResolved { answer, .. } if answer == govrun_govern::AUTO_RULE => {
                answered += 1;
            }
            _ => {}
        }
    }
    (seen || answered > 0).then(|| {
        format!(
            "auto-approve: {} · {answered} auto-approved",
            if on { "on" } else { "off" }
        )
    })
}

/// What `summary` knows of the agent's session beyond its audit events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionFacts {
    /// The session's turns, from its log (`.govrun/sessions/<id>.jsonl`).
    pub turns: Option<u32>,
    /// The workspace had a policy file (`.govrun/policy.toml`): its rules
    /// decided the calls, so the rule count is never `unknown`.
    pub policy: bool,
    /// What the session's subagents spent on their own audit rows, at any
    /// depth, in micro-dollars, and how many there were.
    pub children_micro_usd: u64,
    pub children: u32,
}

/// `govrun summary`: the agent's record in one block. `zone` is
/// `enforced` or `observed` ([`govrun_tui::zone_of`]); `status` is the
/// state word `govrun agents` prints.
pub fn render_summary(
    events: &[Event],
    engine: EngineId,
    zone: &str,
    status: &str,
    color: bool,
) -> String {
    render_summary_with(events, engine, zone, status, SessionFacts::default(), color)
}

/// The zone line's words: [`zone_text`], with `rules unknown` read as
/// `policy file` when the session had one.
fn zone_words(events: &[Event], zone: &str, policy: bool) -> String {
    let text = zone_text(events, zone);
    match text.strip_suffix(" · rules unknown") {
        Some(head) if policy => format!("{head} · policy file"),
        _ => text,
    }
}

/// The last context reading through the tile's shared formatter:
/// `0% · 260 tokens of 1M`, `41% · 82k of 200k`; never `0k of 1000k`.
fn context_text(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|e| match e.kind {
        EventKind::ContextUsage { used, window, .. } => Some(format!(
            "{}% · {}",
            govrun_core::context_pct(used, window),
            govrun_native::pane::context_tokens(u64::from(used), u64::from(window))
        )),
        _ => None,
    })
}

/// Answered asks: those a person answered (allow or deny, never an
/// unattended run's deny or an interrupted one) and those the session's
/// decision model answered (`via decision:<id>`).
fn ask_answers(events: &[Event]) -> (usize, usize) {
    let (mut yours, mut delegated) = (0, 0);
    for (i, e) in events.iter().enumerate() {
        let EventKind::AskResolved { answer, via, .. } = &e.kind else {
            continue;
        };
        if via
            .as_deref()
            .is_some_and(|v| v.starts_with(govrun_govern::decide::DECISION_VIA_PREFIX))
        {
            delegated += 1;
            continue;
        }
        let unattended = events[i + 1..].iter().take(2).any(|x| {
            matches!(&x.kind, EventKind::Verdict { reason: Some(r), .. } if r.starts_with("unattended: "))
        });
        if (answer == "allow" || answer == "deny") && !unattended {
            yours += 1;
        }
    }
    (yours, delegated)
}

/// [`render_summary`] with the session's turns and policy file.
pub fn render_summary_with(
    events: &[Event],
    engine: EngineId,
    zone: &str,
    status: &str,
    facts: SessionFacts,
    color: bool,
) -> String {
    let task = events
        .first()
        .map(|e| e.task_id.to_string())
        .unwrap_or_else(|| "none".to_string());
    let mut models: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut files: HashSet<String> = HashSet::new();
    let mut subagents = 0usize;
    let mut shell = false;
    let mut model_name = String::from("-");
    // Decision calls: count, cost and the last model asked.
    let (mut asked, mut decided, mut decision_model) = (0usize, 0.0f64, String::new());
    let (mut flags, mut critical, mut high) = (0usize, 0usize, 0usize);
    let mut finished = false;
    for e in events {
        // Tool calls written after the finish did not run in the task.
        if finished
            && matches!(
                e.kind,
                EventKind::ToolCall { .. } | EventKind::ToolCallStarted { .. }
            )
        {
            continue;
        }
        match &e.kind {
            EventKind::TaskFinished { .. } => finished = true,
            EventKind::ModelCall {
                provider, model, ..
            } => {
                let name = format!("{}/{}", sanitize(provider), sanitize(model));
                if !models.contains(&name) {
                    models.push(name);
                }
            }
            EventKind::TaskStarted { model, .. } => model_name = sanitize(model),
            EventKind::Decision {
                model, cost_usd, ..
            } => {
                asked += 1;
                if cost_usd.is_finite() && *cost_usd > 0.0 {
                    decided += cost_usd;
                }
                decision_model = sanitize(model);
            }
            EventKind::ToolCall { tool, .. } | EventKind::ToolCallStarted { tool, .. } => {
                shell |= SHELL_TOOLS.contains(&tool.as_str());
            }
            EventKind::ChangeSet { files: changed } => {
                files.extend(changed.iter().map(|f| f.path.clone()));
            }
            EventKind::NetworkDestination { host, source, .. } => {
                // A destination only named in a call reads as named; one
                // on this machine as local.
                let host = if govrun_core::config::is_local_host(host) {
                    format!("{} (local)", sanitize(host))
                } else if source.is_named() {
                    format!("{} (named)", sanitize(host))
                } else {
                    sanitize(host)
                };
                if !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
            EventKind::SubagentSpawned { .. } => subagents += 1,
            // A setting row, not a flag.
            EventKind::Flag { rule, .. } if rule == govrun_govern::AUTO_APPROVE_RULE => {}
            EventKind::Flag { severity, .. } => {
                flags += 1;
                match severity {
                    Severity::Critical => critical += 1,
                    Severity::High => high += 1,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let list = |v: &[String]| {
        if v.is_empty() {
            "none".to_string()
        } else {
            v.join(", ")
        }
    };
    let counts = counts_text(events, zone);
    let counts = match counts.split_once(" · ") {
        Some((checked, blocked)) => {
            let n = govrun_core::calls(events)
                .iter()
                .filter(|c| c.word == "block")
                .count();
            format!("{checked} · {}", paint_if(blocked, RED, color, n))
        }
        None => counts,
    };
    let mut lines = vec![format!("{} {task}", paint_if("agent", HEADING, color, 1))];
    if let Some(name) = govrun_core::recorded_name(events) {
        lines.push(format!("name: {}", sanitize(&name)));
    }
    lines.extend([
        format!("status: {}", sanitize(status)),
        format!(
            "engine: {} · {}",
            govrun_tui::engine_name(engine),
            zone_words(events, zone, facts.policy)
        ),
        format!("model: {model_name}"),
    ]);
    if !models.is_empty() {
        lines.push(format!("models: {}", list(&models)));
    }
    if let Some(turns) = facts.turns {
        lines.push(format!("turns: {turns}"));
    }
    if let Some(context) = context_text(events) {
        lines.push(format!("context: {context}"));
    }
    // What the harness's savers kept off the bill, read back from its
    // `Saved` rows; another engine records none, so no line.
    let saved = govrun_core::savings::SavingsLedger::from_events(events);
    let saved_line = match saved.head_line("session") {
        Some(_) => Some(format!("saved: ≈ {}", saved.amount(" tokens"))),
        None if engine == EngineId::Native => Some("saved: nothing recorded".to_string()),
        None => None,
    };
    if facts.children > 0 {
        // The session total, then its split: this agent's rows and its
        // subagents' (each on its own task).
        let main = (spend_usd(events) * 1_000_000.0).round() as u64;
        let usd = govrun_core::money::usd_text;
        let mut line = format!(
            "spend: {} · main {} · sub-agents {} ({})",
            usd(main.saturating_add(facts.children_micro_usd)),
            usd(main),
            usd(facts.children_micro_usd),
            facts.children
        );
        if events
            .iter()
            .any(|e| matches!(e.kind, EventKind::UsageMissing { .. }))
        {
            line.push_str(" · cost unknown");
        }
        lines.push(line);
    } else {
        lines.push(format!("spend: {}", spend_text(events)));
    }
    // Inside the spend above, counted apart.
    let (yours, delegated) = ask_answers(events);
    if asked > 0 {
        let mut line = format!(
            "decisions: {asked} asked · {decision_model} · {}",
            govrun_core::money::usd_text_f64(decided)
        );
        if delegated > 0 {
            line.push_str(&format!(
                " · {delegated} answered by {}",
                govrun_core::decision_short(&decision_model)
            ));
        }
        lines.push(line);
    }
    // Asks the decision model answered, apart from the user's own.
    if delegated > 0 {
        lines.push(format!(
            "asks answered: {yours} by you · {delegated} by {}",
            govrun_core::decision_short(&decision_model)
        ));
    }
    if let Some(l) = saved_line {
        lines.push(l);
    }
    lines.extend([
        counts,
        verdicts_line(events, color),
        if files.is_empty() && shell {
            "files: not tracked for shell".to_string()
        } else {
            format!("files changed: {}", files.len())
        },
        // Launched engines emit no network, sub-agent or flag events yet:
        // `not tracked`, not a zero that reads as checked.
        if hosts.is_empty() {
            "network: not tracked".to_string()
        } else {
            format!("network: {}", list(&hosts))
        },
        if subagents == 0 {
            "sub-agents: not tracked".to_string()
        } else {
            format!("sub-agents: {subagents}")
        },
        if flags == 0 {
            "flags: not tracked".to_string()
        } else {
            format!(
                "flags: {flags} ({}, {})",
                paint_if(&format!("{critical} critical"), BOLD_RED, color, critical),
                paint_if(&format!("{high} high"), RED, color, high),
            )
        },
    ]);
    let (floor_blocked, floor_asked, floor_flagged) = floor_counts(events);
    if floor_blocked + floor_asked + floor_flagged > 0 {
        let mut l = format!(
            "floor: {} · asked {floor_asked}",
            paint_if(
                &format!("blocked {floor_blocked}"),
                RED,
                color,
                floor_blocked
            )
        );
        if floor_flagged > 0 {
            l.push_str(&format!(" · flagged {floor_flagged}"));
        }
        lines.push(l);
    }
    if let Some(auto) = auto_line(events) {
        lines.push(auto);
    }
    lines.join("\n")
}

/// The plain path's exit lines (`govrun launch --plain`, another engine
/// on the terminal): [`render_summary`], then the same two closing lines
/// as every other path ([`govrun_core::exit_line`] with the recorded
/// name, the task id, the status, [`counts_text`] and the spend, then
/// [`govrun_core::audit_line`]).
pub fn render_finished(
    events: &[Event],
    task_id: uuid::Uuid,
    engine: EngineId,
    zone: &str,
    exit_code: i32,
    audit_path: &str,
    color: bool,
) -> String {
    let status = govrun_core::FinishReason::of(events)
        .unwrap_or_else(|| govrun_core::FinishReason::from_exit_code(Some(exit_code)));
    let name = govrun_core::recorded_name(events).unwrap_or_default();
    let spend = spend_usd(events);
    let micro = if spend.is_finite() && spend > 0.0 {
        (spend * 1_000_000.0).round() as u64
    } else {
        0
    };
    let unknown = events
        .iter()
        .any(|e| matches!(e.kind, EventKind::UsageMissing { .. }));
    let mut exit = [govrun_core::exit_line_costed(
        &sanitize(&name),
        &task_id.to_string(),
        status.as_str(),
        &counts_text(events, zone),
        Some(micro),
        unknown,
    )];
    govrun_core::sign_off(govrun_tui::EXIT_BRAND, &mut exit);
    let [exit] = exit;
    format!(
        "{}\n{}\n{}",
        render_summary(events, engine, zone, status.as_str(), color),
        exit,
        govrun_core::audit_line(sanitize(audit_path)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_core::VerdictKind;

    #[test]
    fn the_summary_context_reads_the_tiles_words() {
        let row = |used, window| {
            context_text(&[ev(EventKind::ContextUsage {
                used,
                window,
                soft_cap_pct: 60,
                spills: 0,
                compactions: 0,
            })])
            .unwrap()
        };
        assert_eq!(row(260, 1_000_000), "0% · 260 tokens of 1M");
        assert_eq!(row(0, 1_000_000), "0% · 0 tokens of 1M");
        assert_eq!(row(82_000, 200_000), "41% · 82k of 200k");
        for r in [row(260, 1_000_000), row(0, 1_000_000)] {
            assert!(!r.contains("0k") && !r.contains("1000k"), "{r}");
        }
    }
    use uuid::Uuid;

    fn ev(kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: Uuid::nil(),
            at: chrono::Utc::now(),
            kind,
        }
    }

    #[test]
    fn a_local_destination_reads_as_local_in_the_report() {
        let out = render_summary(
            &[ev(EventKind::NetworkDestination {
                host: "localhost".into(),
                port: 3000,
                initiator: "mcp".into(),
                source: govrun_core::DestSource::Named,
            })],
            EngineId::Native,
            "full",
            "active",
            false,
        );
        assert!(out.contains("network: localhost (local)"), "{out}");
    }

    #[test]
    fn the_receipt_and_summary_count_decision_calls() {
        let decision = |cost: f64| {
            ev(EventKind::Decision {
                model: "jev-latest".into(),
                route: "typesafe systemone".into(),
                question_ids: vec!["is_ok".into()],
                answers: vec![govrun_core::AuditAnswer {
                    id: "is_ok".into(),
                    kind: "yes_no".into(),
                    value: "0.94".into(),
                    confidence: None,
                }],
                input_tokens: 100,
                output_tokens: 2,
                cost_usd: cost,
                cost_unknown: false,
                latency_ms: 12,
                purpose: "decision test".into(),
            })
        };
        let events = vec![
            ev(EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "anthropic".into(),
                model: "claude-haiku-4-5".into(),
                input_tokens: 1000,
                output_tokens: 10,
                cost_usd: 0.01,
                latency_ms: 5,
                context_files: vec![],
                route: None,
            }),
            decision(0.004),
            decision(0.006),
        ];
        // The spend counts the decision calls beside the model call.
        assert!((spend_usd(&events) - 0.02).abs() < 1e-9);
        let out = render_summary(&events, EngineId::Native, "observed", "active", false);
        assert!(out.contains("spend: $0.02"), "{out}");
        assert!(
            out.contains("decisions: 2 asked · jev-latest · $0.01"),
            "{out}"
        );
        // The receipt: the spend line holds them, the decisions line names them.
        let f = govrun_native::receipt::Facts {
            events: events.clone(),
            workspace: std::path::PathBuf::from("/w/shop"),
            session: "s".into(),
            state: Some("done".into()),
            ..Default::default()
        };
        let text = govrun_native::receipt::build(&f).plain(100);
        assert!(
            text.iter()
                .any(|l| l.contains("spend $0.02 · 1 model call")),
            "{text:#?}"
        );
        assert!(
            text.iter()
                .any(|l| l.contains("decisions · 2 asked · jev-latest · $0.01")),
            "{text:#?}"
        );
        // No decision call: no line.
        let out = render_summary(&events[..1], EngineId::Native, "observed", "active", false);
        assert!(!out.contains("decisions:"), "{out}");
    }

    #[test]
    fn the_summary_reads_the_saved_rows_back() {
        let saved = |source: &str, tokens: u64, usd: f64| {
            ev(EventKind::Saved {
                source: source.into(),
                tokens,
                usd,
                count: 1,
            })
        };
        let events = vec![
            started(false),
            model_call(0.5),
            saved("strategist", 23_000, 0.046),
            saved("cache", 18_000, 0.0324),
            saved("strategist", 1_000, 0.002),
        ];
        let out = render_summary(&events, EngineId::Native, "observed", "completed", false);
        assert!(out.contains("\nsaved: ≈ 24k tokens · $0.08\n"), "{out}");
        let none = render_summary(
            &events[..2],
            EngineId::Native,
            "observed",
            "completed",
            false,
        );
        assert!(none.contains("\nsaved: nothing recorded\n"), "{none}");
        let other = render_summary(
            &events[..2],
            EngineId::ClaudeCode,
            "observed",
            "completed",
            false,
        );
        assert!(!other.contains("saved:"), "{other}");
    }

    fn started(enforced: bool) -> Event {
        ev(EventKind::TaskStarted {
            engine: EngineId::Native,
            model: "claude-sonnet-5".into(),
            cwd: "/w".into(),
            pid: None,
            enforced: Some(enforced),
            rules: Some(0),
            name: None,
            session: None,
            continues: None,
        })
    }

    fn model_call(cost: f64) -> Event {
        ev(EventKind::ModelCall {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            provider: "anthropic".into(),
            route: None,
            model: "claude-sonnet-5".into(),
            input_tokens: 10,
            output_tokens: 10,
            cost_usd: cost,
            latency_ms: 1,
            context_files: vec![],
        })
    }

    fn finished(cost: f64, reason: govrun_core::FinishReason) -> Event {
        ev(EventKind::TaskFinished {
            cost_usd: cost,
            files_changed: 0,
            flags: 0,
            exit_code: None,
            reason: Some(reason),
            error: None,
        })
    }

    fn tool_call(tool: &str) -> [Event; 2] {
        [
            ev(EventKind::ToolCallStarted {
                tool: tool.into(),
                summary: "ls".into(),
                subject: String::new(),
            }),
            ev(EventKind::ToolCall {
                tool: tool.into(),
                command: Some("ls".into()),
                paths: vec![],
                exit_code: Some(0),
                bytes_returned: 33,
                error: None,
            }),
        ]
    }

    fn verdict(tool: &str, v: VerdictKind) -> Event {
        ev(EventKind::Verdict {
            tool: tool.into(),
            verdict: v,
            rule: Some("rule".into()),
            reason: None,
        })
    }

    #[test]
    fn the_exit_line_says_cost_unknown_when_a_call_had_no_usage() {
        let missing = Event {
            kind: EventKind::UsageMissing {
                provider: "p".into(),
                model: "m".into(),
            },
            ..model_call(0.0)
        };
        let out = render_finished(
            &[model_call(0.0), missing],
            uuid::Uuid::nil(),
            EngineId::Native,
            "observed",
            0,
            "/a",
            false,
        );
        assert!(out.contains("$0.00 · cost unknown"), "{out}");
    }

    #[test]
    fn spend_says_cost_unknown_when_a_call_had_no_usage() {
        let missing = Event {
            kind: EventKind::UsageMissing {
                provider: "cerebras".into(),
                model: "m".into(),
            },
            ..model_call(0.0)
        };
        assert_eq!(
            spend_text(&[model_call(0.0), missing]),
            "$0.00 · cost unknown"
        );
        assert_eq!(spend_text(&[model_call(0.0)]), "$0.00");
    }

    #[test]
    fn spend_reads_under_a_cent_and_never_na() {
        use govrun_core::FinishReason::{Completed, Interrupted};
        let cheap = [
            started(false),
            model_call(0.00116),
            finished(0.0, Completed),
        ];
        assert_eq!(spend_text(&cheap), "$0.0012");
        // The finish record's total counts when no model call was priced.
        let total = [started(false), finished(0.00116, Completed)];
        assert_eq!(spend_text(&total), "$0.0012");
        // Interrupted before any priced call: what it spent so far.
        let cut = [started(false), finished(0.0, Interrupted)];
        assert_eq!(spend_text(&cut), "$0.00");
        let out = render_summary(&cut, EngineId::Native, "observed", "interrupted", false);
        assert!(out.contains("\nspend: $0.00\n"), "{out}");
        assert!(!out.contains("n/a"), "{out}");
        let out = render_summary(&cheap, EngineId::Native, "observed", "completed", false);
        assert!(out.contains("\nspend: $0.0012\n"), "{out}");
        assert_eq!(
            spend_text(&[model_call(f64::NAN), model_call(-1.0)]),
            "$0.00"
        );
        assert_eq!(spend_text(&[model_call(0.05), model_call(0.07)]), "$0.12");
    }

    #[test]
    fn counts_use_the_modes_words_everywhere() {
        let mut enforced = vec![started(true)];
        enforced.extend(tool_call("bash"));
        enforced.insert(2, verdict("bash", VerdictKind::Allow));
        assert_eq!(counts_text(&enforced, "enforced"), "1 checked · 0 blocked");
        let out = render_summary(&enforced, EngineId::Native, "enforced", "completed", false);
        assert!(out.contains("\n1 checked · 0 blocked\n"), "{out}");
        assert!(out.contains("\n  verdicts: allow 1\n"), "{out}");
        let id = Uuid::new_v4();
        let fin = render_finished(&enforced, id, EngineId::Native, "enforced", 0, "/a", false);
        assert!(fin.contains("\n1 checked · 0 blocked\n"), "{fin}");
        // The closing lines are the shared ones: the recorded name (the
        // workspace `w`, no name in the start), the short id, the status,
        // the counts, the spend, then the indented audit path.
        assert!(
            fin.ends_with(&format!(
                "\nGovRun · agent w ({}) · completed · 1 checked · 0 blocked · $0.00\n  audit /a",
                &id.to_string()[..8]
            )),
            "{fin}"
        );
        assert!(!fin.contains("finished:"), "{fin}");

        // An ask the turn's stop closed is not a block.
        let mut cut = vec![started(true)];
        cut.push(ev(EventKind::ToolCallStarted {
            tool: "bash".into(),
            summary: "rm".into(),
            subject: String::new(),
        }));
        cut.push(ev(EventKind::Verdict {
            tool: "bash".into(),
            verdict: VerdictKind::Ask,
            rule: Some("rule".into()),
            reason: None,
        }));
        cut.push(ev(EventKind::Verdict {
            tool: "bash".into(),
            verdict: VerdictKind::Deny,
            rule: Some("rule".into()),
            reason: Some(govrun_core::INTERRUPTED_REASON.into()),
        }));
        assert_eq!(counts_text(&cut, "enforced"), "1 checked · 0 blocked");

        // Observed: recorded, and the summary names what it counted.
        let mut observed = vec![started(false)];
        observed.extend(tool_call("bash"));
        assert_eq!(counts_text(&observed, "observed"), "1 recorded");
        let out = render_summary(&observed, EngineId::Native, "observed", "completed", false);
        assert!(out.contains("\n1 recorded\n"), "{out}");
        assert!(out.contains("\n  verdicts: no verdict 1\n"), "{out}");
        assert!(!out.contains("verdicts: none"), "{out}");

        // The explicit `recorded` row of an observed call: `recorded N`.
        let mut rec = vec![started(false)];
        rec.extend(tool_call("bash"));
        rec.insert(
            2,
            ev(EventKind::Verdict {
                tool: "bash".into(),
                verdict: VerdictKind::Allow,
                rule: Some(govrun_core::RECORDED_RULE.into()),
                reason: None,
            }),
        );
        assert_eq!(counts_text(&rec, "observed"), "1 recorded");
        assert_eq!(verdict_counts(&rec), [("recorded", 1)]);
        let out = render_summary(&rec, EngineId::Native, "observed", "completed", false);
        assert!(out.contains("\n  verdicts: recorded 1\n"), "{out}");
        assert!(
            !out.contains("allow") && !out.contains("no verdict"),
            "{out}"
        );

        // A blocked call closes without running.
        let blocked = [
            started(true),
            ev(EventKind::ToolCallStarted {
                tool: "bash".into(),
                summary: "rm".into(),
                subject: String::new(),
            }),
            verdict("bash", VerdictKind::Deny),
        ];
        assert_eq!(counts_text(&blocked, "enforced"), "1 checked · 1 blocked");
        let out = render_summary(&blocked, EngineId::Native, "enforced", "completed", false);
        assert!(out.contains("\n  verdicts: block 1\n"), "{out}");

        // No calls at all.
        let none = [started(true)];
        assert_eq!(counts_text(&none, "enforced"), "0 checked · 0 blocked");
        let out = render_summary(&none, EngineId::Native, "enforced", "active", false);
        assert!(out.contains("\n  verdicts: none\n"), "{out}");
    }

    #[test]
    fn summary_adds_turns_and_context_and_a_policy_never_reads_unknown() {
        let mut events = vec![ev(EventKind::TaskStarted {
            engine: EngineId::Native,
            model: "claude-sonnet-5".into(),
            cwd: "/w".into(),
            pid: None,
            enforced: Some(true),
            rules: None,
            name: None,
            session: None,
            continues: None,
        })];
        let plain = render_summary(&events, EngineId::Native, "enforced", "active", false);
        assert!(
            plain.contains("engine: GovRun harness · enforced · rules unknown"),
            "{plain}"
        );
        assert!(
            !plain.contains("turns:") && !plain.contains("context:"),
            "{plain}"
        );
        events.push(ev(EventKind::ContextUsage {
            used: 82_000,
            window: 200_000,
            soft_cap_pct: 60,
            spills: 0,
            compactions: 0,
        }));
        let facts = SessionFacts {
            turns: Some(3),
            policy: true,
            ..Default::default()
        };
        let out = render_summary_with(
            &events,
            EngineId::Native,
            "enforced",
            "active",
            facts,
            false,
        );
        assert!(
            out.contains("engine: GovRun harness · enforced · policy file"),
            "{out}"
        );
        assert!(!out.contains("rules unknown"), "{out}");
        assert!(out.contains("\nturns: 3\n"), "{out}");
        assert!(
            out.contains(&format!(
                "\ncontext: {}\n",
                govrun_core::context_detail(82_000, 200_000)
            )),
            "{out}"
        );
    }

    // ---- the safety floor and auto-approve ----------

    fn flag(rule: &str, what: &str) -> Event {
        ev(EventKind::Flag {
            severity: Severity::Critical,
            rule: rule.into(),
            what: what.into(),
            where_to: None,
        })
    }

    fn floor_events() -> Vec<Event> {
        vec![
            started(true),
            flag(
                govrun_govern::FLOOR_RULE,
                "block · secret-exfiltration: a secret file leaves",
            ),
            flag(govrun_govern::FLOOR_RULE, "ask · privilege: sudo"),
            flag(govrun_govern::FLOOR_RULE, "ask · attack-tools: nmap"),
        ]
    }

    #[test]
    fn flags_list_floor_hits_with_category_and_tier() {
        assert_eq!(
            floor_lines(&floor_events()),
            [
                "floor · secret-exfiltration · block tier · a secret file leaves",
                "floor · privilege · ask tier · sudo",
                "floor · attack-tools · ask tier · nmap",
            ]
        );
        assert!(floor_lines(&[started(true)]).is_empty());
    }

    #[test]
    fn the_summary_counts_the_floor_and_auto_approve() {
        let mut events = floor_events();
        let out = render_summary(&events, EngineId::Native, "enforced", "running", false);
        assert!(
            out.lines().any(|l| l == "floor: blocked 1 · asked 2"),
            "{out}"
        );
        assert!(!out.contains("auto-approve"), "{out}");
        let plain = render_summary(
            &[started(true)],
            EngineId::Native,
            "enforced",
            "running",
            false,
        );
        assert!(!plain.contains("floor:"), "{plain}");

        events.push(flag(govrun_govern::AUTO_APPROVE_RULE, "on"));
        events.push(ev(EventKind::AskResolved {
            ask_id: "c1".into(),
            answer: govrun_govern::AUTO_RULE.into(),
            via: None,
        }));
        let out = render_summary(&events, EngineId::Native, "enforced", "running", false);
        assert!(
            out.lines()
                .any(|l| l == "auto-approve: on · 1 auto-approved"),
            "{out}"
        );
        // The setting row is not a flag: three floor flags, not four.
        assert!(out.lines().any(|l| l.starts_with("flags: 3 ")), "{out}");
    }

    #[test]
    fn a_user_run_floor_ask_counts_as_flagged() {
        let events = vec![
            started(true),
            flag(govrun_govern::FLOOR_RULE, "flag · privilege: sudo"),
        ];
        assert_eq!(floor_counts(&events), (0, 0, 1));
        assert_eq!(
            floor_lines(&events),
            ["floor · privilege · ask tier · flagged · sudo"]
        );
        let out = render_summary(&events, EngineId::Native, "enforced", "running", false);
        assert!(
            out.lines()
                .any(|l| l == "floor: blocked 0 · asked 0 · flagged 1"),
            "{out}"
        );
    }
}
