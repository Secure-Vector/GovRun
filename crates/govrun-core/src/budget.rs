//! The spend budget: a session limit and a month limit in dollars, from
//! the user's config (`[budget] session_usd`, `month_usd`). A repository
//! policy may set the same keys to tighten them, never to loosen them.
//! Off by default. Amounts are micro-dollars.

use crate::savings::usd2;

/// The share of a limit at which the transcript warns, in percent.
pub const WARN_PCT: u64 = 80;

/// `[budget]` limits, in micro-dollars.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    pub session: Option<u64>,
    pub month: Option<u64>,
}

/// Dollars as micro-dollars; `None` unless a positive, finite amount.
pub fn micro_from_usd(usd: f64) -> Option<u64> {
    (usd.is_finite() && usd > 0.0 && usd < 1e9).then(|| (usd * 1_000_000.0).round() as u64)
}

fn min_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

impl Limits {
    /// `[budget]` in TOML text (the user config or a policy file). No
    /// table is no limit; a key other than `session_usd` or `month_usd`,
    /// or an amount that is not a positive number, is an error naming it.
    pub fn from_toml(text: &str) -> Result<Limits, String> {
        let t: toml::Table = text.parse().map_err(|e| format!("{e}"))?;
        let Some(v) = t.get("budget") else {
            return Ok(Limits::default());
        };
        Limits::from_value(v)
    }

    /// `[budget]` as a parsed TOML value.
    pub fn from_value(v: &toml::Value) -> Result<Limits, String> {
        let t = v
            .as_table()
            .ok_or_else(|| "[budget] must be a table".to_string())?;
        let mut out = Limits::default();
        for (k, v) in t {
            let usd = v
                .as_float()
                .or_else(|| v.as_integer().map(|i| i as f64))
                .and_then(micro_from_usd)
                .ok_or_else(|| format!("[budget] {k} must be a positive number of dollars"))?;
            match k.as_str() {
                "session_usd" => out.session = Some(usd),
                "month_usd" => out.month = Some(usd),
                _ => return Err(format!("[budget] has no key {k}")),
            }
        }
        Ok(out)
    }

    /// Each limit tightened by `policy`'s: the lower of the two.
    pub fn tightened_by(self, policy: Limits) -> Limits {
        Limits {
            session: min_opt(self.session, policy.session),
            month: min_opt(self.month, policy.month),
        }
    }

    pub fn is_unset(&self) -> bool {
        self.session.is_none() && self.month.is_none()
    }
}

/// Which limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Session,
    Month,
}

/// How the user raises the `kind` limit, as the budget lines end.
pub fn raise_hint(kind: Kind) -> &'static str {
    match kind {
        Kind::Session => "/budget raises it",
        Kind::Month => "[budget] month_usd in the config raises it",
    }
}

impl Kind {
    fn scope(self) -> &'static str {
        match self {
            Kind::Session => "this session",
            Kind::Month => "this month",
        }
    }
}

/// A session's budget: the user's limits, the policy's, `/budget`'s
/// change for this session, and what this machine spent this month
/// before the session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpendBudget {
    pub user: Limits,
    pub policy: Limits,
    /// `/budget <usd>` (`Some(Some(x))`) or `/budget off` (`Some(None)`)
    /// for this session; `None` keeps the user's config.
    pub session_set: Option<Option<u64>>,
    /// This machine's model spend this month as the audit files said
    /// when the budget was last based ([`SpendBudget::rebase_month`]).
    pub month_prior: u64,
    /// The session spend already inside [`SpendBudget::month_prior`] at
    /// that moment (a resumed session's earlier calls), so the month
    /// counts it once and never counts an earlier month's.
    pub month_skip: u64,
    /// Spend of the session before a mid-session `/resume`: still this
    /// session's, added to the resumed agent's own.
    pub carried: u64,
    /// Audit files the month figure could not read (`u32::MAX`: the
    /// folder itself); the figure is low by what they hold.
    pub month_unreadable: u32,
}

impl SpendBudget {
    pub fn new(user: Limits, policy: Limits, month_prior: u64) -> SpendBudget {
        SpendBudget {
            user,
            policy,
            session_set: None,
            month_prior,
            month_skip: 0,
            carried: 0,
            month_unreadable: 0,
        }
    }

    /// Bases the month on `month_all` (this machine's model spend this
    /// month, every audit file read now) while the session has spent
    /// `spent_now`: the month reads `month_all` plus what is spent from
    /// here on.
    pub fn rebase_month(&mut self, month_all: u64, spent_now: u64, unreadable: u32) {
        self.month_prior = month_all;
        self.month_skip = spent_now;
        self.month_unreadable = unreadable;
    }

    /// The month's spend once the session has spent `spent`.
    pub fn month_spent(&self, spent: u64) -> u64 {
        self.month_prior
            .saturating_add(spent)
            .saturating_sub(self.month_skip)
    }

    /// `month spend: 2 audit files unreadable · the month figure is low`,
    /// when the month limit is on and some audit could not be read.
    pub fn month_note(&self) -> Option<String> {
        if self.month_limit().is_none() || self.month_unreadable == 0 {
            return None;
        }
        Some(if self.month_unreadable == u32::MAX {
            "month spend: the audit folder is unreadable · the month figure is low".to_string()
        } else {
            format!(
                "month spend: {} unreadable · the month figure is low",
                if self.month_unreadable == 1 {
                    "1 audit file".to_string()
                } else {
                    format!("{} audit files", self.month_unreadable)
                }
            )
        })
    }

    /// The session limit in force.
    pub fn session_limit(&self) -> Option<u64> {
        min_opt(
            self.session_set.unwrap_or(self.user.session),
            self.policy.session,
        )
    }

    /// The month limit in force.
    pub fn month_limit(&self) -> Option<u64> {
        min_opt(self.user.month, self.policy.month)
    }

    /// Any limit in force.
    pub fn is_on(&self) -> bool {
        self.session_limit().is_some() || self.month_limit().is_some()
    }

    /// What this session may still spend, having spent `spent`; `None`
    /// with no limit.
    pub fn remaining(&self, spent: u64) -> Option<u64> {
        let s = self.session_limit().map(|l| l.saturating_sub(spent));
        let m = self
            .month_limit()
            .map(|l| l.saturating_sub(self.month_spent(spent)));
        min_opt(s, m)
    }

    /// The limit that leaves the least to spend, having spent `spent`, as
    /// `(remaining, limit)`; the session's on a tie, `None` with no limit.
    pub fn binding(&self, spent: u64) -> Option<(u64, u64)> {
        self.binding_kind(spent).map(|(r, l, _)| (r, l))
    }

    /// [`SpendBudget::binding`] with which limit it is.
    pub fn binding_kind(&self, spent: u64) -> Option<(u64, u64, Kind)> {
        let s = self
            .session_limit()
            .map(|l| (l.saturating_sub(spent), l, Kind::Session));
        let m = self
            .month_limit()
            .map(|l| (l.saturating_sub(self.month_spent(spent)), l, Kind::Month));
        match (s, m) {
            (Some(s), Some(m)) if m.0 < s.0 => Some(m),
            (Some(s), _) => Some(s),
            (None, m) => m,
        }
    }

    /// The limit `spent` has reached, the session's first.
    pub fn reached(&self, spent: u64) -> Option<Kind> {
        if self.session_limit().is_some_and(|l| spent >= l) {
            return Some(Kind::Session);
        }
        if self
            .month_limit()
            .is_some_and(|l| self.month_spent(spent) >= l)
        {
            return Some(Kind::Month);
        }
        None
    }

    /// The limit and the spend against it for `kind`.
    fn against(&self, kind: Kind, spent: u64) -> Option<(u64, u64)> {
        match kind {
            Kind::Session => self.session_limit().map(|l| (spent, l)),
            Kind::Month => self.month_limit().map(|l| (self.month_spent(spent), l)),
        }
    }

    /// The limit whose [`WARN_PCT`] mark the spend crossed going from
    /// `before` to `after`, with that limit (to warn once per limit).
    pub fn crossed_warning(&self, before: u64, after: u64) -> Option<(Kind, u64)> {
        [Kind::Session, Kind::Month].into_iter().find_map(|k| {
            let (b, l) = self.against(k, before)?;
            let (a, _) = self.against(k, after)?;
            let mark = l.saturating_mul(WARN_PCT) / 100;
            (b < mark && a >= mark && a < l).then_some((k, l))
        })
    }

    /// `budget: $1.60 of $2.00 this session · the turn stops at the limit
    /// · /budget raises it`
    pub fn warn_line(&self, kind: Kind, spent: u64) -> String {
        let (s, l) = self.against(kind, spent).unwrap_or((spent, 0));
        let how = raise_hint(kind);
        format!(
            "budget: {} of {} {} · the turn stops at the limit · {how}",
            usd2(s),
            usd2(l),
            kind.scope()
        )
    }

    /// The line while a limit is reached: `budget reached · $2.00 this
    /// session · /budget <usd> raises it for this session · /budget off`.
    pub fn reached_line(&self, kind: Kind) -> String {
        match kind {
            Kind::Session if self.policy.session == self.session_limit() => format!(
                "budget reached · {} this session · set by the repository policy, which /budget cannot raise",
                usd2(self.session_limit().unwrap_or(0))
            ),
            Kind::Session => format!(
                "budget reached · {} this session · /budget <usd> raises it for this session · /budget off",
                usd2(self.session_limit().unwrap_or(0))
            ),
            Kind::Month => format!(
                "budget reached · {} this month · [budget] month_usd in the config raises it",
                usd2(self.month_limit().unwrap_or(0))
            ),
        }
    }

    /// The spend as the row under the input shows it with a session
    /// limit: `$0.42 of $2.00`; `None` without one.
    pub fn spend_text(&self, spent: u64) -> Option<String> {
        self.session_limit()
            .map(|l| format!("{} of {}", usd2(spent), usd2(l)))
    }

    /// `/budget`: both limits and the spend against each.
    pub fn show_lines(&self, spent: u64) -> Vec<String> {
        let policy = |set: Option<u64>, in_force: Option<u64>| {
            if set.is_some() && set == in_force {
                " · set by the repository policy"
            } else {
                ""
            }
        };
        let session = match self.session_limit() {
            Some(l) => format!(
                "budget: session {} of {}{}",
                usd2(spent),
                usd2(l),
                policy(self.policy.session, Some(l))
            ),
            None => format!("budget: session {} · no limit", usd2(spent)),
        };
        let month_spent = self.month_spent(spent);
        let month = match self.month_limit() {
            Some(l) => format!(
                "budget: month {} of {}{}",
                usd2(month_spent),
                usd2(l),
                policy(self.policy.month, Some(l))
            ),
            None => "budget: month · no limit".to_string(),
        };
        let mut out = vec![session, month];
        out.extend(self.month_note());
        out.push("/budget <usd> sets this session's limit · /budget off removes it".to_string());
        out
    }

    /// `/budget <usd>`: the session limit for this session. A policy limit
    /// is a ceiling the user cannot raise here. Returns the old and new
    /// limits as the audit says them.
    pub fn set_session(&mut self, micro: u64) -> Result<(String, String), String> {
        if let Some(p) = self.policy.session
            && micro > p
        {
            return Err(format!(
                "budget unchanged · the repository policy sets {} for a session, which /budget cannot raise",
                usd2(p)
            ));
        }
        let old = limit_word(self.session_limit());
        self.session_set = Some(Some(micro));
        Ok((old, limit_word(self.session_limit())))
    }

    /// `/budget off`: no session limit for this session, unless the
    /// policy sets one.
    pub fn set_off(&mut self) -> Result<(String, String), String> {
        if let Some(p) = self.policy.session {
            return Err(format!(
                "budget unchanged · the repository policy sets {} for a session, which /budget cannot remove",
                usd2(p)
            ));
        }
        let old = limit_word(self.session_limit());
        self.session_set = Some(None);
        Ok((old, limit_word(self.session_limit())))
    }
}

/// `$2.00`, or `off` with no limit (the audit row's words).
pub fn limit_word(limit: Option<u64>) -> String {
    limit.map_or_else(|| "off".to_string(), usd2)
}

/// The audit flag row for a `/budget` change: `user · session · budget ·
/// $2.00 → $5.00`.
pub fn change_row(old: &str, new: &str) -> String {
    format!("user · session · budget · {old} → {new}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: u64 = 1_000_000;

    #[test]
    fn config_reads_both_keys_and_refuses_the_rest() {
        let l = Limits::from_toml("[budget]\nsession_usd = 2.00\nmonth_usd = 40\n").unwrap();
        assert_eq!(l.session, Some(2 * D));
        assert_eq!(l.month, Some(40 * D));
        assert_eq!(Limits::from_toml("x = 1\n").unwrap(), Limits::default());
        assert!(Limits::from_toml("[budget]\nsession_usd = -1\n").is_err());
        assert!(Limits::from_toml("[budget]\nsession_usd = \"2\"\n").is_err());
        assert!(Limits::from_toml("[budget]\nday_usd = 1\n").is_err());
    }

    #[test]
    fn the_policy_tightens_and_never_loosens() {
        let user = Limits {
            session: Some(5 * D),
            month: None,
        };
        let policy = Limits {
            session: Some(2 * D),
            month: Some(40 * D),
        };
        let both = user.tightened_by(policy);
        assert_eq!(both.session, Some(2 * D));
        assert_eq!(both.month, Some(40 * D));
        let loose = Limits {
            session: Some(9 * D),
            month: None,
        };
        assert_eq!(user.tightened_by(loose).session, Some(5 * D));
    }

    #[test]
    fn warning_reached_and_the_month() {
        let mut b = SpendBudget::new(
            Limits {
                session: Some(2 * D),
                month: Some(40 * D),
            },
            Limits::default(),
            30 * D,
        );
        assert_eq!(b.crossed_warning(D, 1_500_000), None);
        assert_eq!(
            b.crossed_warning(1_500_000, 1_600_000),
            Some((Kind::Session, 2 * D))
        );
        assert_eq!(
            b.warn_line(Kind::Session, 1_600_000),
            "budget: $1.60 of $2.00 this session · the turn stops at the limit · /budget raises it"
        );
        assert_eq!(b.reached(2 * D), Some(Kind::Session));
        assert_eq!(
            b.reached_line(Kind::Session),
            "budget reached · $2.00 this session · /budget <usd> raises it for this session · /budget off"
        );
        assert_eq!(b.spend_text(420_000).as_deref(), Some("$0.42 of $2.00"));
        // Raised past the session: the month (30 before + 10 now) stops it.
        b.set_session(50 * D).unwrap();
        assert_eq!(b.reached(9 * D), None);
        assert_eq!(b.reached(10 * D), Some(Kind::Month));
        assert_eq!(b.remaining(4 * D), Some(6 * D));
    }

    #[test]
    fn a_rebased_month_counts_a_resumed_sessions_calls_once() {
        let mut b = SpendBudget::new(
            Limits {
                session: None,
                month: Some(40 * D),
            },
            Limits::default(),
            0,
        );
        // The audit says $39 this month, $3 of it this resumed session's
        // own earlier calls, which the session already counts; $5 of the
        // session's spend was last month and is not in the audit figure.
        b.rebase_month(39 * D, 8 * D, 0);
        assert_eq!(b.month_spent(8 * D), 39 * D);
        assert_eq!(b.reached(8 * D + D / 2), None);
        assert_eq!(b.reached(9 * D), Some(Kind::Month));
        assert_eq!(b.month_note(), None);
        b.rebase_month(39 * D, 8 * D, 2);
        assert_eq!(
            b.month_note().as_deref(),
            Some("month spend: 2 audit files unreadable · the month figure is low")
        );
        assert!(b.show_lines(8 * D).contains(&b.month_note().unwrap()));
        b.rebase_month(39 * D, 8 * D, u32::MAX);
        assert!(b.month_note().unwrap().contains("folder is unreadable"));
    }

    #[test]
    fn budget_off_is_refused_under_a_policy_limit() {
        let mut b = SpendBudget::new(
            Limits::default(),
            Limits {
                session: Some(2 * D),
                month: None,
            },
            0,
        );
        assert!(b.set_off().unwrap_err().contains("cannot remove"));
        assert!(b.set_session(3 * D).unwrap_err().contains("cannot raise"));
        assert_eq!(
            b.set_session(D).unwrap(),
            ("$2.00".to_string(), "$1.00".to_string())
        );
        let mut free = SpendBudget::default();
        assert_eq!(free.set_session(2 * D).unwrap().0, "off");
        assert_eq!(
            free.set_off().unwrap(),
            ("$2.00".to_string(), "off".to_string())
        );
        assert!(!free.is_on());
        assert_eq!(
            change_row("$2.00", "off"),
            "user · session · budget · $2.00 → off"
        );
    }

    #[test]
    fn the_binding_limit_is_the_one_with_least_left() {
        let mut b = SpendBudget::new(
            Limits {
                session: Some(4 * D),
                month: Some(40 * D),
            },
            Limits::default(),
            0,
        );
        assert_eq!(b.binding(D), Some((3 * D, 4 * D)));
        b.month_prior = 38 * D;
        assert_eq!(b.binding(D), Some((D, 40 * D)));
        assert_eq!(b.binding(5 * D), Some((0, 4 * D)));
        assert_eq!(SpendBudget::default().binding(D), None);
        assert_eq!(b.binding(D).map(|(r, _)| r), b.remaining(D));
    }
}
