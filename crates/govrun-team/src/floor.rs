//! The safety floor for children: a child never runs with more than its
//! parent holds. [`check_child`] compares the parent's [`Grant`] and floor
//! context with the child's before the child starts (tools, mode, budget,
//! depth through [`govrun_govern::floor::child_grant`]; then the egress
//! allow list, the acknowledged categories and the workspace). A refusal
//! is a [`Category::ChildEscalation`] hit: a Block, never acknowledgeable.
//!
//! A separate-session child receives its parent's context through the
//! `GOVRUN_CHILD_*` variables ([`ChildFloor::env`]) and re-checks its own
//! with [`recheck`] before it runs.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use govrun_govern::floor::{Category, Grant, Hit, Mode, child_grant};

pub use govrun_govern::{
    CHILD_ENV_ACKNOWLEDGED as ENV_ACKNOWLEDGED, CHILD_ENV_EGRESS as ENV_EGRESS,
    CHILD_ENV_MODE as ENV_MODE, CHILD_ENV_WORKSPACE as ENV_WORKSPACE,
};
/// Every floor variable.
pub const ENV_ALL: [&str; 4] = [ENV_MODE, ENV_EGRESS, ENV_ACKNOWLEDGED, ENV_WORKSPACE];

/// The floor context a task runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildFloor {
    pub mode: Mode,
    pub workspace: PathBuf,
    /// `[egress].allow`: exact hosts or `*.suffix`.
    pub egress_allow: Vec<String>,
    pub acknowledged: Vec<Category>,
}

impl ChildFloor {
    /// The context a gate in `mode` with `policy` runs with in `workspace`.
    pub fn of(mode: govrun_govern::Mode, policy: &govrun_govern::Policy, workspace: &Path) -> Self {
        ChildFloor {
            mode: floor_mode(mode),
            workspace: workspace.to_path_buf(),
            egress_allow: policy.egress_allow.clone(),
            acknowledged: policy.floor_acknowledged.clone(),
        }
    }

    /// The context `gate` runs with now in `workspace`: its mode and the
    /// floor lists in force (the user's, plus the repository's once the
    /// user confirmed them, even mid-session).
    pub fn of_gate(gate: &govrun_govern::Gate, workspace: &Path) -> Self {
        let (egress_allow, acknowledged) = gate.floor_lists();
        ChildFloor {
            mode: floor_mode(gate.mode()),
            workspace: workspace.to_path_buf(),
            egress_allow,
            acknowledged,
        }
    }

    /// What a child of this context is given: the same, with only the
    /// categories a child may acknowledge (Ask tier, never
    /// `opaque-command`).
    pub fn for_child(&self) -> Self {
        ChildFloor {
            acknowledged: self
                .acknowledged
                .iter()
                .copied()
                .filter(|c| c.can_acknowledge())
                .collect(),
            ..self.clone()
        }
    }

    /// The variables a separate-session child reads its context from.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            (ENV_MODE, self.mode.name().to_string()),
            (ENV_WORKSPACE, self.workspace.display().to_string()),
            (ENV_EGRESS, self.egress_allow.join(",")),
            (
                ENV_ACKNOWLEDGED,
                self.acknowledged
                    .iter()
                    .map(|c| c.name())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        ]
    }

    /// The context from [`ChildFloor::env`]'s variables; `Ok(None)` when
    /// [`ENV_MODE`] is absent (not a child). A variable that does not
    /// parse is a refusal, never a wider context.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<Option<Self>, Hit> {
        let Some(mode) = env(ENV_MODE) else {
            return Ok(None);
        };
        let mode = match mode.trim() {
            "observe" => Mode::Observe,
            "enforce" => Mode::Enforce,
            other => return Err(escalation(&format!("unknown {ENV_MODE} {other:?}"))),
        };
        let workspace = env(ENV_WORKSPACE)
            .filter(|w| !w.trim().is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| escalation(&format!("{ENV_WORKSPACE} is missing")))?;
        let egress_allow = list(env(ENV_EGRESS));
        let mut acknowledged = Vec::new();
        for name in list(env(ENV_ACKNOWLEDGED)) {
            match Category::from_name(&name) {
                Some(c) => acknowledged.push(c),
                None => {
                    return Err(escalation(&format!(
                        "unknown floor category {name:?} in {ENV_ACKNOWLEDGED}"
                    )));
                }
            }
        }
        Ok(Some(ChildFloor {
            mode,
            workspace,
            egress_allow,
            acknowledged,
        }))
    }
}

/// The floor's mode for a gate mode.
pub fn floor_mode(mode: govrun_govern::Mode) -> Mode {
    match mode {
        govrun_govern::Mode::Observe => Mode::Observe,
        govrun_govern::Mode::Enforce => Mode::Enforce,
    }
}

/// `Ok` when the child asks for no more than the parent holds: the grant
/// (tools, mode, budget, depth), then a mode no looser than the parent
/// context's, a workspace inside the parent's, every egress entry covered
/// by the parent's list, and every acknowledged category one the parent
/// acknowledges and a child may acknowledge (Block tier and
/// `opaque-command` never).
pub fn check_child(
    parent: &Grant,
    parent_floor: &ChildFloor,
    child: &Grant,
    child_floor: &ChildFloor,
) -> Result<(), Hit> {
    child_grant(parent, child)?;
    check_floor(parent_floor, child_floor)
}

/// The floor-context half of [`check_child`].
pub fn check_floor(parent: &ChildFloor, child: &ChildFloor) -> Result<(), Hit> {
    if child.mode < parent.mode {
        return Err(escalation(&format!(
            "child mode {} is looser than the parent's {}",
            child.mode.name(),
            parent.mode.name()
        )));
    }
    let (pw, cw) = (resolved(&parent.workspace), resolved(&child.workspace));
    if pw.as_os_str().is_empty() || !cw.starts_with(&pw) {
        return Err(escalation(&format!(
            "child workspace {} is outside the parent's {}",
            child.workspace.display(),
            parent.workspace.display()
        )));
    }
    let wider: Vec<&str> = child
        .egress_allow
        .iter()
        .filter(|e| !covered(e, &parent.egress_allow))
        .map(String::as_str)
        .collect();
    if !wider.is_empty() {
        return Err(escalation(&format!(
            "child egress allows hosts the parent does not: {}",
            wider.join(", ")
        )));
    }
    let parent_ack: BTreeSet<Category> = parent.acknowledged.iter().copied().collect();
    for c in &child.acknowledged {
        if !c.can_acknowledge() {
            return Err(escalation(&format!(
                "a child can never acknowledge {}",
                c.name()
            )));
        }
        if !parent_ack.contains(c) {
            return Err(escalation(&format!(
                "child acknowledges {}, which the parent does not",
                c.name()
            )));
        }
    }
    Ok(())
}

/// The re-check a separate-session child runs on itself: its own context
/// (`own`, from its policy, workspace and mode) against the one its
/// parent passed in the `GOVRUN_CHILD_*` variables. `Ok` when it is not a
/// child ([`ENV_MODE`] absent).
pub fn recheck(env: &dyn Fn(&str) -> Option<String>, own: &ChildFloor) -> Result<(), Hit> {
    match ChildFloor::from_env(env)? {
        Some(granted) => check_floor(&granted, own),
        None => Ok(()),
    }
}

/// True when every host `entry` admits is admitted by `allow`.
fn covered(entry: &str, allow: &[String]) -> bool {
    let e = entry.trim().to_ascii_lowercase();
    if e.is_empty() {
        return true;
    }
    allow.iter().any(|a| {
        let a = a.trim().to_ascii_lowercase();
        if a == e {
            return true;
        }
        match a.strip_prefix("*.") {
            // `*.x` covers a host under `.x` and a narrower `*.y.x`.
            Some(suffix) => {
                let under = format!(".{suffix}");
                e.strip_prefix("*.").unwrap_or(&e).ends_with(&under)
            }
            None => false,
        }
    })
}

/// The physical path when it exists (a link or `/tmp` alias resolved),
/// else the lexical one.
fn resolved(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| lexical(p))
}

/// `.` dropped and `..` folded without touching the disk.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn list(v: Option<String>) -> Vec<String> {
    v.map(|s| {
        s.split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

fn escalation(reason: &str) -> Hit {
    Hit::new(Category::ChildEscalation, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn ctx(ws: &str, egress: &[&str], ack: &[Category]) -> ChildFloor {
        ChildFloor {
            mode: Mode::Observe,
            workspace: PathBuf::from(ws),
            egress_allow: egress.iter().map(|s| s.to_string()).collect(),
            acknowledged: ack.to_vec(),
        }
    }

    fn grant(tools: &[&str], depth: u32) -> Grant {
        Grant {
            mode: Mode::Observe,
            tools: tools.iter().map(|s| s.to_string()).collect(),
            budget_micro_usd: 1_000_000,
            depth,
        }
    }

    #[test]
    fn a_child_asking_for_a_wider_egress_list_is_refused() {
        let parent = ctx("/ws", &["api.github.com", "*.example.com"], &[]);
        for ok in [
            vec!["api.github.com"],
            vec!["docs.example.com", "*.a.example.com"],
            vec![],
        ] {
            let child = ctx("/ws", &ok, &[]);
            assert!(check_floor(&parent, &child).is_ok(), "{ok:?}");
        }
        for wide in [
            vec!["api.github.com", "evil.test"],
            vec!["*.com"],
            vec!["example.com"],
            vec!["*.github.com"],
        ] {
            let child = ctx("/ws", &wide, &[]);
            let hit = check_floor(&parent, &child).unwrap_err();
            assert_eq!(hit.category(), Category::ChildEscalation, "{wide:?}");
            assert!(hit.reason().contains("egress"), "{}", hit.reason());
        }
    }

    #[test]
    fn a_child_never_acknowledges_more_than_its_parent_or_a_block_name() {
        let parent = ctx(
            "/ws",
            &[],
            &[
                Category::AttackTools,
                Category::Privilege,
                Category::OpaqueCommand,
            ],
        );
        let given = parent.for_child();
        assert_eq!(
            given.acknowledged,
            [Category::AttackTools, Category::Privilege]
        );
        assert!(check_floor(&parent, &given).is_ok());
        for bad in [
            Category::Persistence,
            Category::OpaqueCommand,
            Category::AuditTamper,
            Category::SecretExfiltration,
        ] {
            let child = ctx("/ws", &[], &[bad]);
            assert!(check_floor(&parent, &child).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_child_stays_in_the_workspace_and_mode() {
        let parent = ctx("/ws", &[], &[]);
        assert!(check_floor(&parent, &ctx("/ws/sub", &[], &[])).is_ok());
        for ws in ["/", "/other", "/ws/../other", "/wsx"] {
            assert!(check_floor(&parent, &ctx(ws, &[], &[])).is_err(), "{ws}");
        }
        let strict = ChildFloor {
            mode: Mode::Enforce,
            ..parent.clone()
        };
        assert!(check_floor(&strict, &parent).is_err());
        assert!(check_floor(&parent, &strict).is_ok());
    }

    #[test]
    fn the_grant_is_checked_first() {
        let p = ctx("/ws", &[], &[]);
        let hit =
            check_child(&grant(&["read"], 0), &p, &grant(&["read", "bash"], 1), &p).unwrap_err();
        assert!(hit.reason().contains("bash"), "{}", hit.reason());
        assert!(check_child(&grant(&["read"], 0), &p, &grant(&["read"], 1), &p).is_ok());
    }

    #[test]
    fn the_env_round_trips_and_a_child_rechecks_its_own_policy() {
        let parent = ctx("/ws", &["api.github.com"], &[Category::Privilege]);
        let vars: HashMap<&str, String> = parent.for_child().env().into_iter().collect();
        let get = |k: &str| vars.get(k).cloned();
        assert_eq!(ChildFloor::from_env(&get).unwrap(), Some(parent.clone()));
        assert!(recheck(&get, &parent).is_ok());
        // Its own policy opens a host the parent never allowed.
        let own = ctx(
            "/ws",
            &["api.github.com", "evil.test"],
            &[Category::Privilege],
        );
        assert!(recheck(&get, &own).is_err());
        // Looser than the mode it was given.
        let enforce: HashMap<&str, String> = ChildFloor {
            mode: Mode::Enforce,
            ..parent.clone()
        }
        .env()
        .into_iter()
        .collect();
        assert!(recheck(&|k: &str| enforce.get(k).cloned(), &parent).is_err());
        // Not a child: nothing to check.
        assert!(recheck(&|_: &str| None, &own).is_ok());
        // A garbled variable refuses.
        let bad = |k: &str| match k {
            ENV_MODE => Some("observe".to_string()),
            ENV_WORKSPACE => Some("/ws".to_string()),
            ENV_ACKNOWLEDGED => Some("audit-tamper-ish".to_string()),
            _ => None,
        };
        assert!(recheck(&bad, &parent).is_err());
    }
}
