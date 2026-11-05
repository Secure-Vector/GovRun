//! This machine's month, read from its audit files: the model spend (for
//! the `[budget] month_usd` limit) and the `Saved` rows (for `govrun
//! summary --month`). Read-only; an unreadable task is skipped.

use std::path::Path;

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use govrun_audit::LocalAudit;
use govrun_core::EventKind;
use govrun_core::savings::SavingsLedger;
use uuid::Uuid;

/// What the audit files hold for a month.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MonthTotals {
    /// The sum of `cost_usd` on model calls, in micro-dollars.
    pub spend_micro_usd: u64,
    /// The `Saved` rows, summed by source.
    pub savings: SavingsLedger,
    /// Calls this month whose provider sent no usage: the spend is low by
    /// what they cost.
    pub unreported_calls: u32,
    /// Tasks with a model call or a saving this month.
    pub tasks: u32,
    /// Audit files that could not be read (`u32::MAX`: the folder): the
    /// figures are low by what they hold.
    pub unreadable: u32,
}

/// Midnight on the first of `now`'s month, local time, as UTC.
pub fn month_start(now: DateTime<Local>) -> DateTime<Utc> {
    Local
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .earliest()
        .map_or_else(|| now.with_timezone(&Utc), |d| d.with_timezone(&Utc))
}

/// The month from `since` in the audit folder `dir`, leaving out the task
/// `exclude` (the session asking, which counts its own spend live). A
/// file untouched since `since` is not read.
pub fn month_totals(dir: &Path, since: DateTime<Utc>, exclude: Option<Uuid>) -> MonthTotals {
    let audit = LocalAudit::existing(dir);
    let mut out = MonthTotals::default();
    // No folder yet: nothing spent, nothing unread.
    if !dir.exists() {
        return out;
    }
    let Ok(ids) = audit.list_tasks() else {
        out.unreadable = u32::MAX;
        return out;
    };
    for id in ids {
        if Some(id) == exclude {
            continue;
        }
        let touched = std::fs::metadata(audit.task_file(id))
            .and_then(|m| m.modified())
            .map(DateTime::<Utc>::from);
        if touched.is_ok_and(|t| t < since) {
            continue;
        }
        let Ok(events) = audit.read_task(id) else {
            out.unreadable = out.unreadable.saturating_add(1);
            continue;
        };
        let mut counted = false;
        for e in events.iter().filter(|e| e.at >= since) {
            match &e.kind {
                EventKind::ModelCall { cost_usd, .. } => {
                    if cost_usd.is_finite() && *cost_usd > 0.0 {
                        out.spend_micro_usd = out
                            .spend_micro_usd
                            .saturating_add((cost_usd * 1_000_000.0).round() as u64);
                    }
                    counted = true;
                }
                EventKind::Saved { .. } => {
                    out.savings.add_event(&e.kind);
                    counted = true;
                }
                EventKind::UsageMissing { .. } => {
                    out.unreported_calls = out.unreported_calls.saturating_add(1);
                }
                _ => {}
            }
        }
        out.tasks += u32::from(counted);
    }
    out
}

/// `govrun summary --month`: `saved this month ≈ 1.2M tokens · $3.40`,
/// the per-source table, or `nothing saved this month` when no session
/// recorded a saving.
pub fn summary_lines(m: &MonthTotals) -> Vec<String> {
    let unknown = if m.unreported_calls > 0 {
        " · cost unknown"
    } else {
        ""
    };
    match m.savings.head_line("month") {
        None => vec![format!("nothing saved this month{unknown}")],
        Some(head) => std::iter::once(format!(
            "{head} · {}{unknown}",
            if m.tasks == 1 {
                "1 session".to_string()
            } else {
                format!("{} sessions", m.tasks)
            }
        ))
        .chain(m.savings.table_lines())
        .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_core::Event;

    fn ev(task: Uuid, at: DateTime<Utc>, kind: EventKind) -> Event {
        Event {
            prev: None,
            id: Uuid::new_v4(),
            task_id: task,
            at,
            kind,
        }
    }

    fn call(task: Uuid, at: DateTime<Utc>, usd: f64) -> Event {
        ev(
            task,
            at,
            EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "anthropic".into(),
                route: None,
                model: "claude-sonnet-5".into(),
                input_tokens: 100,
                output_tokens: 10,
                cost_usd: usd,
                latency_ms: 1,
                context_files: Vec::new(),
            },
        )
    }

    fn saved(task: Uuid, at: DateTime<Utc>, source: &str, tokens: u64, usd: f64) -> Event {
        ev(
            task,
            at,
            EventKind::Saved {
                source: source.into(),
                tokens,
                usd,
                count: 2,
            },
        )
    }

    #[test]
    fn a_month_with_a_call_without_usage_says_cost_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let since = month_start(Local::now());
        let now = Utc::now().max(since);
        let t = Uuid::new_v4();
        audit.append(&call(t, now, 0.0)).unwrap();
        audit
            .append(&ev(
                t,
                now,
                EventKind::UsageMissing {
                    provider: "p".into(),
                    model: "m".into(),
                },
            ))
            .unwrap();
        let m = month_totals(dir.path(), since, None);
        assert_eq!(m.unreported_calls, 1);
        assert_eq!(
            summary_lines(&m),
            vec!["nothing saved this month · cost unknown".to_string()]
        );
        assert_eq!(
            summary_lines(&MonthTotals::default()),
            vec!["nothing saved this month".to_string()]
        );
    }

    #[test]
    fn the_month_sums_two_audit_files_and_skips_the_session_and_last_month() {
        let dir = tempfile::tempdir().unwrap();
        let audit = LocalAudit::open(dir.path()).unwrap();
        let since = month_start(Local::now());
        let now = Utc::now().max(since);
        let before = since - chrono::Duration::days(3);
        let (a, b, me) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for e in [
            call(a, before, 9.0),
            call(a, now, 1.25),
            saved(a, now, "cache", 400_000, 0.72),
            call(b, now, 0.75),
            saved(b, now, "strategist", 20_000, 0.06),
            saved(b, now, "cache", 100_000, 0.18),
            call(me, now, 5.0),
        ] {
            audit.append(&e).unwrap();
        }
        let m = month_totals(dir.path(), since, Some(me));
        assert_eq!(m.spend_micro_usd, 2_000_000);
        assert_eq!(m.tasks, 2);
        // Cache reads were sent: only the strategist's tokens count.
        assert_eq!(m.savings.tokens(), 20_000);
        assert_eq!(m.savings.micro_usd(), 960_000);
        let lines = summary_lines(&m);
        assert_eq!(
            lines[0],
            "saved this month ≈ 20k tokens · $0.96 · 2 sessions"
        );
        assert!(lines[2].starts_with("context strategist"), "{lines:?}");
        assert!(lines[3].starts_with("prompt cache"), "{lines:?}");
        assert!(lines[3].contains("4"), "two rows of two: {lines:?}");
        assert_eq!(
            summary_lines(&MonthTotals::default()),
            vec!["nothing saved this month"]
        );
    }
}
