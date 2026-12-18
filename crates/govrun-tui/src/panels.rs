//! Multi-line panels: flags table, task summary and welcome screen.
//!
//! Color means security state only: deny red, ask amber, allow green, flag
//! severity dim/amber/red/bold red. Headings are bold in the text tone; every escape is named in `crate::theme`.

use std::collections::HashSet;

use govrun_core::{EngineId, Event, EventKind, Severity, VerdictKind};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const RESET: &str = crate::theme::SGR_RESET;
const HEADING: &str = crate::theme::SGR_HEADING;
const RED: &str = crate::theme::SGR_BLOCK;
const AMBER: &str = crate::theme::SGR_ASK;
const GREEN: &str = crate::theme::SGR_ALLOW;
const DIM: &str = "\x1b[2m";
const BOLD_RED: &str = crate::theme::SGR_BLOCK_BOLD;

fn paint(text: &str, sgr: &str, color: bool) -> String {
    if color {
        format!("{sgr}{text}{RESET}")
    } else {
        text.to_string()
    }
}

/// Replaces every C0 and C1 control character (ESC, BEL, newline, tab and the
/// rest), the bidi embedding, override and isolate controls, and the bidi
/// marks (LRM U+200E, RLM U+200F, ALM U+061C) with U+FFFD, so external text
/// cannot inject terminal escapes, reorder a row or break it.
pub fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            let u = c as u32;
            if u < 0x20
                || (0x7f..=0x9f).contains(&u)
                || (0x202a..=0x202e).contains(&u)
                || (0x2066..=0x2069).contains(&u)
                || matches!(u, 0x200e | 0x200f | 0x061c)
            {
                '\u{FFFD}'
            } else {
                c
            }
        })
        .collect()
}

/// Sanitizes `s` and truncates it to `max` display columns, ending in "...".
fn clip(s: &str, max: usize) -> String {
    let s = sanitize(s);
    if s.width() <= max {
        return s;
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 3 > max {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push_str("...");
    out
}

/// Paints `text` only when `n` is non-zero, so zero counts stay neutral.
fn paint_if(text: &str, sgr: &str, color: bool, n: usize) -> String {
    paint(text, sgr, color && n > 0)
}

fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Low => "low",
        Severity::Medium => "medium",
        Severity::High => "high",
        Severity::Critical => "critical",
    }
}

fn severity_sgr(s: Severity) -> &'static str {
    match s {
        Severity::Low => DIM,
        Severity::Medium => AMBER,
        Severity::High => RED,
        Severity::Critical => BOLD_RED,
    }
}

fn verdict_sgr(v: VerdictKind) -> &'static str {
    match v {
        VerdictKind::Allow => GREEN,
        VerdictKind::Deny => RED,
        VerdictKind::Ask => AMBER,
    }
}

/// True when color output is allowed: `NO_COLOR` unset or empty, and stdout is a terminal.
pub fn color_enabled() -> bool {
    govrun_mascot::color_enabled()
}

/// Renders the `Flag` events as an aligned table, or `flags: not tracked`.
pub fn render_flags(events: &[Event], color: bool) -> String {
    let flags: Vec<(Severity, [String; 5])> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Flag {
                severity,
                rule,
                what,
                where_to,
            } => Some((*severity, rule, what, where_to)),
            _ => None,
        })
        .enumerate()
        .map(|(i, (sev, rule, what, where_to))| {
            (
                sev,
                [
                    (i + 1).to_string(),
                    severity_str(sev).to_string(),
                    clip(rule, 24),
                    clip(what, 48),
                    where_to
                        .as_deref()
                        .map(|w| clip(w, 64))
                        .unwrap_or_else(|| "-".to_string()),
                ],
            )
        })
        .collect();
    if flags.is_empty() {
        // Launched engines emit no flags yet: `not tracked`, as the
        // summary says, not a `no flags` that reads as checked.
        return "flags: not tracked".to_string();
    }

    let header = ["#", "severity", "rule", "what", "where"];
    let mut widths: Vec<usize> = header.iter().map(|h| h.width()).collect();
    for (_, cells) in &flags {
        for (w, c) in widths.iter_mut().zip(cells) {
            *w = (*w).max(c.width());
        }
    }
    let last = header.len() - 1;
    let line = |cells: Vec<String>, raw: &[&str]| -> String {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            out.push_str(cell);
            if i < last {
                let pad = widths[i].saturating_sub(raw[i].width());
                out.push_str(&" ".repeat(pad + 2));
            }
        }
        out
    };

    let mut lines = Vec::with_capacity(flags.len() + 2);
    lines.push(line(
        header.iter().map(|h| paint(h, HEADING, color)).collect(),
        &header,
    ));
    lines.push(
        widths
            .iter()
            .map(|w| crate::glyph("─", "-").repeat(*w))
            .collect::<Vec<_>>()
            .join("  "),
    );
    for (sev, cells) in &flags {
        let raw: Vec<&str> = cells.iter().map(String::as_str).collect();
        let mut shown = cells.to_vec();
        shown[1] = paint(&cells[1], severity_sgr(*sev), color);
        lines.push(line(shown, &raw));
    }
    lines.join("\n")
}

/// True when `govrun summary` says an agent's files are not tracked: no
/// change set was recorded and a shell tool ran (its changes cannot be
/// attributed; govrun does not snapshot the directory). The view's
/// finished card uses the same test, so the two never disagree.
pub fn files_not_tracked(events: &[Event]) -> bool {
    let mut changed = false;
    let mut shell = false;
    for e in events {
        match &e.kind {
            EventKind::ToolCall { tool, .. } | EventKind::ToolCallStarted { tool, .. } => {
                shell |= SHELL_TOOLS.contains(&tool.as_str());
            }
            EventKind::ChangeSet { files } => changed |= !files.is_empty(),
            _ => {}
        }
    }
    shell && !changed
}

/// Tool names that run shell commands; their file changes cannot be
/// attributed from the hook alone.
pub const SHELL_TOOLS: &[&str] = &[
    "Bash",
    "bash",
    "shell",
    "run_shell_command",
    "exec_command",
    "local_shell",
];

/// `enforced` when app verdicts decided the task's tool calls, `observed`
/// when govrun only watched: from `TaskStarted`, or for older records from
/// whether any verdict was recorded.
pub fn zone_of(events: &[Event]) -> &'static str {
    let recorded = events.iter().find_map(|e| match &e.kind {
        EventKind::TaskStarted { enforced, .. } => *enforced,
        _ => None,
    });
    let enforced = recorded.unwrap_or_else(|| {
        events
            .iter()
            .any(|e| matches!(e.kind, EventKind::Verdict { .. }))
    });
    if enforced { "enforced" } else { "observed" }
}

/// The zone with what it rests on: `enforced · unchecked (app error)`
/// when the app's rules did not load for a call, `enforced · 0 rules`
/// when the launch recorded no app rules, `enforced · N rules` or
/// `enforced · rules unknown` otherwise; `observed` as it is. The view's
/// finished card says the same.
pub fn zone_text(events: &[Event], zone: &str) -> String {
    if zone != "enforced" {
        return sanitize(zone);
    }
    if events
        .iter()
        .any(|e| matches!(e.kind, EventKind::VerdictUnavailable { .. }))
    {
        return "enforced · unchecked (app error)".to_string();
    }
    let rules = events.iter().find_map(|e| match &e.kind {
        EventKind::TaskStarted { rules, .. } => *rules,
        _ => None,
    });
    rules_text(rules.map(|n| n as usize))
}

/// `enforced · N rules` (`1 rule`), or `enforced · rules unknown` when
/// the launch recorded no count: never the bare word.
pub fn rules_text(rules: Option<usize>) -> String {
    match rules {
        Some(1) => "enforced · 1 rule".to_string(),
        Some(n) => format!("enforced · {n} rules"),
        None => "enforced · rules unknown".to_string(),
    }
}

/// The call count in the zone's word: `N recorded` on an observed task,
/// `N checked` on an enforced one; one per tool call (see
/// [`govrun_core::calls`]), as the view's cards count them.
pub fn calls_text(events: &[Event], zone: &str) -> String {
    let n = govrun_core::calls(events).len();
    let word = if zone == "observed" {
        "recorded"
    } else {
        "checked"
    };
    format!("{n} {word}")
}

/// Renders the end-of-task summary for a task's events. `zone` is
/// `enforced` or `observed` (see [`zone_of`]); `status` is the task's state
/// word, from the same function `govrun tasks` uses.
pub fn render_summary(
    events: &[Event],
    engine: EngineId,
    zone: &str,
    status: &str,
    color: bool,
) -> String {
    let task = events
        .first()
        .map(|e| e.task_id.to_string())
        .unwrap_or_else(|| "none".to_string());

    let mut models: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut spend: Option<f64> = None;
    let mut files: HashSet<String> = HashSet::new();
    let mut subagents = 0usize;
    let mut shell = false;
    let mut model_name = String::from("-");
    let (mut allow, mut deny, mut ask) = (0usize, 0usize, 0usize);
    let (mut flags, mut critical, mut high) = (0usize, 0usize, 0usize);

    let mut finished = false;
    for e in events {
        // Tool calls written after the finish (a killed engine's relay)
        // did not run as part of the task.
        if finished
            && matches!(
                e.kind,
                EventKind::ToolCall { .. } | EventKind::ToolCallStarted { .. }
            )
        {
            continue;
        }
        if matches!(e.kind, EventKind::TaskFinished { .. }) {
            finished = true;
        }
        match &e.kind {
            EventKind::ModelCall {
                provider,
                model,
                cost_usd,
                ..
            } => {
                let name = format!("{}/{}", sanitize(provider), sanitize(model));
                if !models.contains(&name) {
                    models.push(name);
                }
                let total = spend.get_or_insert(0.0);
                if cost_usd.is_finite() && *cost_usd >= 0.0 {
                    *total += cost_usd;
                }
            }
            EventKind::TaskStarted { model, .. } => model_name = sanitize(model),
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
            EventKind::Verdict { verdict, .. } => match verdict {
                VerdictKind::Allow => allow += 1,
                VerdictKind::Deny => deny += 1,
                VerdictKind::Ask => ask += 1,
            },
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
    let spend = spend
        .map(|s| format!("${s:.2}"))
        .unwrap_or_else(|| "n/a".to_string());
    let verdict = |v: VerdictKind, n: usize| {
        let text = format!("{} {n}", v.as_str());
        paint_if(&text, verdict_sgr(v), color, n)
    };

    // One count per call, blocked and running ones included. An observed
    // task cannot block: its denies are what would have been blocked.
    let counts = if zone == "observed" {
        let mut text = calls_text(events, zone);
        if deny > 0 {
            text.push_str(&format!(" · {deny} would block"));
        }
        text
    } else {
        format!(
            "{} · {}",
            calls_text(events, zone),
            paint_if(&format!("{deny} blocked"), RED, color, deny)
        )
    };
    let mut lines = vec![format!("{} {task}", paint("agent", HEADING, color))];
    if let Some(name) = govrun_core::recorded_name(events) {
        lines.push(format!("name: {}", sanitize(&name)));
    }
    lines.extend([
        format!("status: {}", sanitize(status)),
        format!("engine: {} · {}", engine.as_str(), zone_text(events, zone)),
        format!("model: {model_name}"),
    ]);
    // Model calls with their own names; the task's model alone is above.
    if !models.is_empty() {
        lines.push(format!("models: {}", list(&models)));
    }
    lines.extend([
        format!("spend: {spend}"),
        counts,
        if allow + deny + ask == 0 {
            "  verdicts: none".to_string()
        } else {
            format!(
                "  verdicts: {} · {} · {}",
                verdict(VerdictKind::Allow, allow),
                verdict(VerdictKind::Deny, deny),
                verdict(VerdictKind::Ask, ask),
            )
        },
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
    lines.join("\n")
}

/// Renders the end-of-task summary plus the closing `finished:` line the
/// launcher prints when a harness exits. Shared by the plain launcher and
/// the governed view.
pub fn render_finished(
    events: &[Event],
    engine: EngineId,
    visibility: &str,
    exit_code: i32,
    audit_path: &str,
    color: bool,
) -> String {
    format!(
        "{}\nfinished: exit {exit_code} · events {} · audit {}",
        render_summary(
            events,
            engine,
            visibility,
            govrun_core::FinishReason::of(events)
                .unwrap_or_else(|| govrun_core::FinishReason::from_exit_code(Some(exit_code)))
                .as_str(),
            color
        ),
        events.len(),
        sanitize(audit_path),
    )
}

/// Renders the welcome screen: the GOVRUN wordmark with its SecureVector
/// line, the detected engines and the app state. GovRun is the frame, so
/// no mascot here.
pub fn render_welcome(
    version: &str,
    engines: &[(String, Option<String>)],
    connected: bool,
    color: bool,
) -> String {
    let mode = if color {
        govrun_mascot::ColorMode::detect()
    } else {
        govrun_mascot::ColorMode::None
    };
    let mut lines = vec![
        welcome_banner(version, mode),
        String::new(),
        paint("engines:", HEADING, color),
    ];
    if engines.is_empty() {
        lines.push("  none found on PATH".to_string());
    }
    for (id, version) in engines {
        lines.push(format!(
            "  {} {}",
            sanitize(id),
            version
                .as_deref()
                .map(sanitize)
                .unwrap_or_else(|| "unknown".to_string())
        ));
    }
    lines.push(if connected {
        "app: connected".to_string()
    } else {
        crate::brand::APP_NOT_CONNECTED.to_string()
    });
    lines.join("\n")
}

/// The `doctor` line naming how the Guardian mascot is drawn, one clause:
/// `mascot: Guardian · blocks (default)`, `· image (kitty)`,
/// `· image (iterm2)` or `· off`.
pub fn render_mascot_line() -> String {
    mascot_line(govrun_mascot::detect())
}

fn mascot_line(renderer: Option<govrun_mascot::Renderer>) -> String {
    format!(
        "mascot: Guardian · {}",
        renderer.map_or("off", |r| r.label())
    )
}

use crate::brand::TAGLINE;

/// The welcome banner, no mascot: the GovRun wordmark with the version
/// (bare) small beside its last row, the descriptor directly under the
/// letters, then the tagline. Without colour the wordmark is plain
/// `#` blocks and nothing is painted.
pub fn welcome_banner(version: &str, mode: govrun_mascot::ColorMode) -> String {
    let color = mode != govrun_mascot::ColorMode::None;
    let mut lines = crate::wordmark::wordmark(mode);
    let version = sanitize(version);
    if let Some(last) = lines.last_mut() {
        last.push_str(&format!("  {}", paint(&version, DIM, color)));
    }
    lines.push(crate::welcome::harness_by_line(mode));
    lines.push(TAGLINE.to_string());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brand::{TAGLINE_SHORT, brand_line};
    use chrono::Utc;
    use govrun_core::ChangedFile;
    use uuid::Uuid;

    fn ev(task_id: Uuid, kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id,
            at: Utc::now(),
            kind,
        }
    }

    fn flag(sev: Severity, rule: &str, what: &str, where_to: Option<&str>) -> EventKind {
        EventKind::Flag {
            severity: sev,
            rule: rule.to_string(),
            what: what.to_string(),
            where_to: where_to.map(str::to_string),
        }
    }

    fn model(provider: &str, name: &str, cost: f64) -> EventKind {
        EventKind::ModelCall {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            provider: provider.to_string(),
            route: None,
            model: name.to_string(),
            input_tokens: 10,
            output_tokens: 5,
            cost_usd: cost,
            latency_ms: 100,
            context_files: vec![],
        }
    }

    fn verdict(v: VerdictKind) -> EventKind {
        EventKind::Verdict {
            tool: "bash".to_string(),
            verdict: v,
            rule: None,
            reason: None,
        }
    }

    fn fixture() -> (Uuid, Vec<Event>) {
        let t = Uuid::new_v4();
        let events = vec![
            ev(
                t,
                EventKind::TaskStarted {
                    engine: EngineId::Native,
                    model: "claude".to_string(),
                    cwd: "/tmp/p".to_string(),
                    pid: None,
                    enforced: None,
                    rules: None,
                    name: None,
                    session: None,
                    continues: None,
                },
            ),
            ev(t, model("anthropic", "claude", 0.25)),
            ev(t, model("anthropic", "claude", 0.5)),
            ev(
                t,
                EventKind::ToolCall {
                    tool: "bash".to_string(),
                    command: Some("ls".to_string()),
                    paths: vec![],
                    exit_code: Some(0),
                    bytes_returned: 3,
                    error: None,
                },
            ),
            ev(
                t,
                EventKind::ChangeSet {
                    files: vec![
                        ChangedFile {
                            path: "a.rs".to_string(),
                            added: 1,
                            removed: 0,
                            protected: false,
                        },
                        ChangedFile {
                            path: "b.rs".to_string(),
                            added: 2,
                            removed: 1,
                            protected: false,
                        },
                    ],
                },
            ),
            ev(
                t,
                EventKind::NetworkDestination {
                    host: "api.example.com".to_string(),
                    port: 443,
                    initiator: "govrun".to_string(),
                    source: Default::default(),
                },
            ),
            ev(t, verdict(VerdictKind::Allow)),
            ev(t, verdict(VerdictKind::Allow)),
            ev(t, verdict(VerdictKind::Deny)),
            ev(t, verdict(VerdictKind::Ask)),
            ev(
                t,
                flag(
                    Severity::Critical,
                    "secret-exfil",
                    "API key in output",
                    Some("stdout"),
                ),
            ),
            ev(t, flag(Severity::Low, "wide-glob", "broad file read", None)),
        ];
        (t, events)
    }

    #[test]
    fn flags_table_aligns_columns() {
        // Fancy glyphs whatever the shell's terminal.
        crate::glyphs::force(Some(false));
        let (_, events) = fixture();
        let out = render_flags(&events, false);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("#  severity  rule"));
        assert!(lines[1].starts_with("─  ────────  ────────────"));
        assert!(lines[2].contains("critical") && lines[3].contains("low"));
        let rule_col = lines[0].find("rule").unwrap();
        assert_eq!(lines[2].find("secret-exfil"), Some(rule_col));
        assert_eq!(lines[3].find("wide-glob"), Some(rule_col));
        let what_col = lines[0].find("what").unwrap();
        assert_eq!(lines[2].find("API key"), Some(what_col));
        assert_eq!(lines[3].find("broad"), Some(what_col));
        assert!(lines[3].ends_with('-'));
    }

    #[test]
    fn flag_text_cannot_inject_escapes() {
        let t = Uuid::new_v4();
        let events = vec![ev(
            t,
            flag(
                Severity::High,
                "r\x1b[31m",
                "x\x1b]52;c;evil\x07\nnext",
                Some("a\rb"),
            ),
        )];
        let out = render_flags(&events, false);
        assert!(!out.contains('\x1b') && !out.contains('\x07') && !out.contains('\r'));
        assert_eq!(out.lines().count(), 3);
        assert_eq!(sanitize("\u{9b}a\tb"), "\u{FFFD}a\u{FFFD}b");
    }

    #[test]
    fn sanitize_strips_bidi_and_keeps_text() {
        assert_eq!(sanitize("a\u{202e}b\u{2066}c"), "a\u{FFFD}b\u{FFFD}c");
        assert_eq!(sanitize("é 日本 \u{1F600}"), "é 日本 \u{1F600}");
    }

    #[test]
    fn sanitize_strips_the_bidi_marks() {
        assert_eq!(
            sanitize("a\u{200e}b\u{200f}c\u{061c}d"),
            "a\u{FFFD}b\u{FFFD}c\u{FFFD}d"
        );
        // The neighbouring zero-width joiners stay (emoji sequences use them).
        assert_eq!(sanitize("a\u{200d}b"), "a\u{200d}b");
    }

    #[test]
    fn long_rule_and_what_are_truncated() {
        let t = Uuid::new_v4();
        let events = vec![ev(
            t,
            flag(
                Severity::Low,
                &"r".repeat(40),
                &"w".repeat(80),
                Some(&"p".repeat(90)),
            ),
        )];
        let out = render_flags(&events, false);
        let row = out.lines().nth(2).unwrap();
        assert!(row.contains(&format!("{}...", "r".repeat(21))));
        assert!(row.contains(&format!("{}...", "w".repeat(45))));
        assert!(!row.contains(&"r".repeat(22)));
        assert!(row.ends_with(&format!("{}...", "p".repeat(61))));
    }

    #[test]
    fn summary_dedupes_files_and_skips_bad_costs() {
        let t = Uuid::new_v4();
        let change = |p: &str| EventKind::ChangeSet {
            files: vec![ChangedFile {
                path: p.to_string(),
                added: 1,
                removed: 0,
                protected: false,
            }],
        };
        let events = vec![
            ev(t, change("a.rs")),
            ev(t, change("a.rs")),
            ev(t, model("p", "m", f64::NAN)),
            ev(t, model("p", "m", -1.0)),
            ev(t, model("p", "m", 0.5)),
        ];
        let out = render_summary(&events, EngineId::Native, "full", "active", false);
        assert!(out.contains("files changed: 1"));
        assert!(out.contains("spend: $0.50"));
    }

    #[test]
    fn mascot_line_labels() {
        use govrun_mascot::Renderer;
        assert_eq!(
            mascot_line(Some(Renderer::Kitty)),
            "mascot: Guardian · image (kitty)"
        );
        assert_eq!(
            mascot_line(Some(Renderer::Blocks)),
            "mascot: Guardian · blocks (default)"
        );
        assert_eq!(mascot_line(None), "mascot: Guardian · off");
    }

    #[test]
    fn empty_flags() {
        // The same words the summary uses when no flag was tracked.
        assert_eq!(render_flags(&[], false), "flags: not tracked");
    }

    fn started_with(t: Uuid, enforced: bool, rules: Option<u32>) -> Event {
        ev(
            t,
            EventKind::TaskStarted {
                engine: EngineId::ClaudeCode,
                model: "claude".to_string(),
                cwd: "/w".to_string(),
                pid: None,
                enforced: Some(enforced),
                rules,
                name: None,
                session: None,
                continues: None,
            },
        )
    }

    #[test]
    fn observed_summary_never_says_blocked() {
        let t = Uuid::new_v4();
        let start = ev(
            t,
            EventKind::ToolCallStarted {
                tool: "bash".to_string(),
                summary: "ls".to_string(),
                subject: String::new(),
            },
        );
        let quiet = vec![started_with(t, false, None), start.clone()];
        let out = render_summary(&quiet, EngineId::ClaudeCode, "observed", "active", false);
        assert!(out.contains("\n1 recorded\n"), "{out}");
        assert!(!out.contains("blocked"), "{out}");
        assert!(out.contains("verdicts: none"), "{out}");
        let denied = vec![
            started_with(t, false, None),
            start,
            ev(t, verdict(VerdictKind::Deny)),
        ];
        let out = render_summary(&denied, EngineId::ClaudeCode, "observed", "active", false);
        // The deny closes the started call: one call, not two.
        assert!(out.contains("\n1 recorded · 1 would block\n"), "{out}");
        let out = render_summary(&denied, EngineId::ClaudeCode, "enforced", "active", false);
        assert!(out.contains("\n1 checked · 1 blocked\n"), "{out}");
    }

    #[test]
    fn summary_carries_the_rule_count_and_app_error() {
        let t = Uuid::new_v4();
        let none = vec![started_with(t, true, Some(0))];
        assert_eq!(zone_text(&none, "enforced"), "enforced · 0 rules");
        let out = render_summary(&none, EngineId::ClaudeCode, "enforced", "completed", false);
        assert!(
            out.contains("engine: claude-code · enforced · 0 rules"),
            "{out}"
        );
        let some = vec![started_with(t, true, Some(3))];
        assert_eq!(zone_text(&some, "enforced"), "enforced · 3 rules");
        let unknown = vec![started_with(t, true, None)];
        assert_eq!(zone_text(&unknown, "enforced"), "enforced · rules unknown");
        let err = vec![
            started_with(t, true, None),
            ev(
                t,
                EventKind::VerdictUnavailable {
                    tool: "Bash".to_string(),
                    reason: "timeout".to_string(),
                },
            ),
        ];
        assert_eq!(
            zone_text(&err, "enforced"),
            "enforced · unchecked (app error)"
        );
        assert_eq!(zone_text(&none, "observed"), "observed");
        assert_eq!(calls_text(&err, "enforced"), "1 checked");
    }

    #[test]
    fn doctor_brand_line_carries_the_one_tagline() {
        assert_eq!(
            brand_line(),
            "brand: GovRun · the SecureVector harness · every tool call governed, live. Every decision in a local audit. Runs offline with a local model."
        );
        assert!(brand_line().contains(TAGLINE));
        assert_eq!(TAGLINE_SHORT, "a governed coding harness");
    }

    #[test]
    fn summary_counts() {
        let (t, events) = fixture();
        let out = render_summary(&events, EngineId::Native, "full", "active", false);
        let name = govrun_core::recorded_name(&events).expect("started");
        let expected = format!(
            "agent {t}\n\
             name: {name}\n\
             status: active\n\
             engine: govrun · full\n\
             model: claude\n\
             models: anthropic/claude\n\
             spend: $0.75\n\
             5 checked · 1 blocked\n\
             \x20 verdicts: allow 2 · deny 1 · ask 1\n\
             files changed: 2\n\
             network: api.example.com\n\
             sub-agents: not tracked\n\
             flags: 2 (1 critical, 0 high)"
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn a_local_destination_reads_as_local_in_the_receipt() {
        let (t, mut events) = fixture();
        events.push(ev(
            t,
            EventKind::NetworkDestination {
                host: "127.0.0.1".to_string(),
                port: 8766,
                initiator: "mcp".to_string(),
                source: govrun_core::DestSource::Named,
            },
        ));
        let out = render_summary(&events, EngineId::Native, "full", "active", false);
        assert!(
            out.contains("network: api.example.com, 127.0.0.1 (local)"),
            "{out}"
        );
    }

    #[test]
    fn summary_without_model_calls() {
        let out = render_summary(&[], EngineId::Codex, "hooks", "active", false);
        assert!(out.contains("agent none"));
        assert!(!out.contains("name:"), "no record, no name");
        assert!(out.contains("spend: n/a"));
        assert!(
            !out.contains("models:"),
            "no model calls: the task model line says it"
        );
        assert!(out.contains("network: not tracked"));
        assert!(out.contains("sub-agents: not tracked"));
        assert!(out.contains("flags: not tracked"));
    }

    #[test]
    fn welcome_lists_engines_and_detection_off() {
        let engines = vec![
            ("claude-code".to_string(), Some("1.2.3".to_string())),
            ("codex".to_string(), None),
        ];
        let out = render_welcome("0.1.0", &engines, false, false);
        let rows: Vec<&str> = out.lines().collect();
        // No colour, no mascot: the wordmark with the version beside its
        // last row, `harness by SecureVector`, the tagline, a blank row.
        let wm = crate::wordmark(govrun_mascot::ColorMode::None);
        let n = wm.len();
        assert!(rows[0].starts_with(&wm[0]), "{out}");
        assert!(rows[n - 1].ends_with("  0.1.0"), "{out}");
        assert_eq!(rows[n], crate::HARNESS_BY);
        assert_eq!(rows[n + 1], TAGLINE);
        assert_eq!(rows[n + 2], "");
        assert!(out.contains("engines:\n  claude-code 1.2.3\n  codex unknown\n"));
        assert!(out.ends_with(
            "app: not connected: detection off (run the SecureVector app for rule-based and ML detection)"
        ));
        let none = render_welcome("0.1.0", &[], true, false);
        assert!(none.contains("  none found on PATH"));
        assert!(none.ends_with("app: connected"));
    }

    #[test]
    fn color_only_when_asked() {
        let (_, events) = fixture();
        let plain = [
            render_flags(&events, false),
            render_summary(&events, EngineId::Native, "full", "active", false),
            render_welcome("0.1.0", &[], false, false),
        ];
        let colored = [
            render_flags(&events, true),
            render_summary(&events, EngineId::Native, "full", "active", true),
            render_welcome("0.1.0", &[], false, true),
        ];
        for p in &plain {
            assert!(!p.contains('\x1b'));
        }
        for c in &colored {
            assert!(c.contains("\x1b["));
        }
        assert!(colored[0].contains("\x1b[1;31mcritical"));
        assert!(colored[1].contains("\x1b[32mallow 2"));
        assert!(colored[1].contains("\x1b[31mdeny 1"));
        assert!(colored[1].contains("\x1b[33mask 1"));
        assert!(colored[1].contains("(\x1b[1;31m1 critical\x1b[0m, 0 high)"));
    }

    #[test]
    fn welcome_banner_is_the_wordmark_and_securevector_without_a_bot() {
        use govrun_mascot::ColorMode;
        let b = welcome_banner("0.1.0", ColorMode::TrueColor);
        let rows: Vec<String> = b.lines().map(govrun_mascot::strip_ansi).collect();
        let wm: Vec<String> = crate::wordmark(ColorMode::TrueColor)
            .iter()
            .map(|r| govrun_mascot::strip_ansi(r))
            .collect();
        assert_eq!(rows.len(), wm.len() + 2);
        assert!(rows[0].starts_with(&wm[0]), "the wordmark leads: {b}");
        assert!(rows[wm.len() - 1].ends_with(" 0.1.0") && !rows[wm.len() - 1].contains("v0."));
        assert_eq!(rows[wm.len()], crate::HARNESS_BY);
        assert_eq!(rows[wm.len() + 1], TAGLINE);
        assert!(b.contains("\x1b[38;2;188;212;240mSecureVector"), "accent");
        assert!(!b.contains("122;129;143"), "no grey underline: {b}");
        // No mascot pixels: the bot's shades never appear.
        assert!(!b.contains("218;223;231"), "{b}");
        assert!(!welcome_banner("0.1.0", ColorMode::None).contains('\x1b'));
    }

    #[test]
    fn summary_says_status_zone_and_untracked_shell_files() {
        let t = Uuid::new_v4();
        let events = vec![
            ev(
                t,
                EventKind::TaskStarted {
                    engine: EngineId::ClaudeCode,
                    model: "claude".to_string(),
                    cwd: "/w".to_string(),
                    pid: None,
                    enforced: Some(false),
                    rules: None,
                    name: None,
                    session: None,
                    continues: None,
                },
            ),
            ev(
                t,
                EventKind::ToolCall {
                    tool: "Bash".to_string(),
                    command: Some("touch x".to_string()),
                    paths: vec![],
                    exit_code: None,
                    bytes_returned: 0,
                    error: None,
                },
            ),
            ev(
                t,
                EventKind::TaskFinished {
                    cost_usd: 0.0,
                    files_changed: 0,
                    flags: 0,
                    exit_code: None,
                    reason: Some(govrun_core::FinishReason::StoppedByYou),
                    error: None,
                },
            ),
        ];
        assert_eq!(zone_of(&events), "observed");
        let out = render_summary(
            &events,
            EngineId::ClaudeCode,
            zone_of(&events),
            "stopped by you",
            false,
        );
        assert!(out.contains("status: stopped by you"), "{out}");
        assert!(out.contains("engine: claude-code · observed"), "{out}");
        assert!(out.contains("model: claude"), "{out}");
        assert!(out.contains("files: not tracked for shell"), "{out}");
        assert!(!out.contains("visibility"), "{out}");
    }
}
