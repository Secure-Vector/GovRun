//! A session's spend from its audit rows, subagents included: the
//! session's own task rows plus every task its `SubagentSpawned` rows
//! name, at any depth. The audit is the source; every shown total is
//! checked against this sum.

use uuid::Uuid;

use crate::event::{Event, EventKind, recorded_name};

/// The deepest nesting followed (a loop in the records ends there too).
const MAX_DEPTH: usize = 16;

/// One subagent's priced rows.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildRows {
    pub id: Uuid,
    /// Its recorded name, else the first eight hex digits of its id.
    pub name: String,
    /// 0 for the session's own subagents, 1 for theirs, and so on.
    pub depth: usize,
    /// Its `ModelCall` and `Decision` rows' cost, in dollars.
    pub usd: f64,
    /// Its `ModelCall` rows.
    pub calls: usize,
}

/// A task's priced rows: the sum of its `ModelCall` and `Decision` rows'
/// finite, positive `cost_usd`, and how many `ModelCall` rows it has.
pub fn task_rows(events: &[Event]) -> (f64, usize) {
    let mut usd = 0.0;
    let mut calls = 0;
    for e in events {
        match e.kind {
            EventKind::ModelCall { cost_usd, .. } => {
                calls += 1;
                if cost_usd.is_finite() && cost_usd > 0.0 {
                    usd += cost_usd;
                }
            }
            EventKind::Decision { cost_usd, .. } if cost_usd.is_finite() && cost_usd > 0.0 => {
                usd += cost_usd;
            }
            _ => {}
        }
    }
    (usd + 0.0, calls)
}

/// Every subagent `events` (the session's own rows) started, depth first
/// in spawn order, each once, with its rows read through `read`.
pub fn subagent_rows(events: &[Event], read: &dyn Fn(Uuid) -> Vec<Event>) -> Vec<ChildRows> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    walk(events, 0, read, &mut seen, &mut out);
    out
}

fn walk(
    events: &[Event],
    depth: usize,
    read: &dyn Fn(Uuid) -> Vec<Event>,
    seen: &mut std::collections::HashSet<Uuid>,
    out: &mut Vec<ChildRows>,
) {
    if depth >= MAX_DEPTH {
        return;
    }
    for e in events {
        let EventKind::SubagentSpawned { child_task_id, .. } = &e.kind else {
            continue;
        };
        if !seen.insert(*child_task_id) {
            continue;
        }
        let rows = read(*child_task_id);
        let (usd, calls) = task_rows(&rows);
        let name = recorded_name(&rows).unwrap_or_else(|| {
            let id = child_task_id.simple().to_string();
            id[..8].to_string()
        });
        out.push(ChildRows {
            id: *child_task_id,
            name,
            depth,
            usd,
            calls,
        });
        walk(&rows, depth + 1, read, seen, out);
    }
}

/// The session's total in micro-dollars from its rows and its
/// subagents' (rounded per task, as the harness prices in micro-dollars).
pub fn session_micro(events: &[Event], children: &[ChildRows]) -> u64 {
    let micro = |usd: f64| (usd * 1_000_000.0).round().max(0.0) as u64;
    children
        .iter()
        .map(|c| micro(c.usd))
        .fold(micro(task_rows(events).0), u64::saturating_add)
}

/// The shown total disagrees with the audit's rows by more than rounding
/// (a micro-dollar per row): `Some(line)` for the warning row.
pub fn mismatch(shown_micro: u64, audit_micro: u64, rows: usize) -> Option<String> {
    let slack = rows as u64 + 1;
    (shown_micro.abs_diff(audit_micro) > slack).then(|| {
        format!(
            "spend check · shown {} · audit rows {}",
            crate::money::usd_text(shown_micro),
            crate::money::usd_text(audit_micro)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineId;
    use chrono::Utc;
    use std::collections::HashMap;

    fn ev(task: Uuid, kind: EventKind) -> Event {
        Event {
            id: Uuid::new_v4(),
            task_id: task,
            at: Utc::now(),
            kind,
            prev: None,
        }
    }

    fn call(task: Uuid, usd: f64) -> Event {
        ev(
            task,
            EventKind::ModelCall {
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provider: "fake".into(),
                model: "m".into(),
                input_tokens: 10,
                output_tokens: 5,
                cost_usd: usd,
                latency_ms: 1,
                context_files: Vec::new(),
                route: None,
            },
        )
    }

    fn spawned(task: Uuid, child: Uuid) -> Event {
        ev(
            task,
            EventKind::SubagentSpawned {
                child_task_id: child,
                engine: EngineId::Native,
                model: "m".into(),
            },
        )
    }

    #[test]
    fn children_at_any_depth_count_once() {
        let (main, a, b) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut files: HashMap<Uuid, Vec<Event>> = HashMap::new();
        files.insert(a, vec![call(a, 0.41), spawned(a, b), spawned(a, b)]);
        files.insert(b, vec![call(b, 0.10)]);
        let events = vec![call(main, 0.27), spawned(main, a)];
        let read = |id: Uuid| files.get(&id).cloned().unwrap_or_default();
        let rows = subagent_rows(&events, &read);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].depth, rows[1].depth), (0, 1));
        assert_eq!(session_micro(&events, &rows), 780_000);
        assert!(mismatch(780_000, 780_000, 3).is_none());
        assert!(mismatch(270_000, 780_000, 3).is_some());
    }
}
