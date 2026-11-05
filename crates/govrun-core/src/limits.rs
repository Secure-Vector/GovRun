//! Waiting out a provider's usage limit: the user's `[limits]` settings,
//! the waiting lines and the audit flag words.
//!
//! When a model call is refused for a usage limit and the provider says
//! when it resets, the turn sleeps until then and tries the same call
//! again; without a reset time it tries again every few minutes, up to a
//! cap. Nothing here guesses a reset time.

use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

/// The default cap on one wait (`[limits] resume_wait_max`).
pub const DEFAULT_WAIT_MAX: Duration = Duration::from_secs(6 * 3600);
/// How often a limit without a reset time is tried again.
pub const DEFAULT_RETRY_EVERY: Duration = Duration::from_secs(5 * 60);
/// The most jitter added after a known reset time.
pub const DEFAULT_JITTER_MAX: Duration = Duration::from_secs(20);
/// The shortest wait for a known reset time (a `retry-after: 0` would
/// otherwise try again at once, round after round).
pub const MIN_RESET_WAIT: Duration = Duration::from_secs(30);
/// The audit flag rule of a limit wait's end.
pub const LIMIT_RULE: &str = "limit";

/// `[limits]` in the user config, as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LimitsConfig {
    /// `false` fails the turn on a usage limit, as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_on_reset: Option<bool>,
    /// The longest one wait may last: `6h`, `90m`, `45s`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_wait_max: Option<String>,
    /// The ceiling on one model call in seconds; unset sizes it from the
    /// request (see `govrun_provider::call_deadline`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_deadline_s: Option<u64>,
    /// Minutes with no activity after which an unattended task or a
    /// sub-agent is stopped: 1 to 1440, or `0` / `"off"` for never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_minutes: Option<IdleValue>,
    /// Jobs (`job start`) one session may run at once: 1 to 64.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jobs: Option<u64>,
}

/// `[limits] idle_minutes` as written: a number of minutes or the word
/// `off`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IdleValue {
    Minutes(i64),
    Word(String),
}

/// The default `[limits] idle_minutes`.
pub const DEFAULT_IDLE_MINUTES: u64 = 15;
/// The largest `idle_minutes`: a day.
pub const MAX_IDLE_MINUTES: u64 = 1440;

/// The idle limit a number of minutes or the word `off` names: `None`
/// for never (`0`, `off`), else 1 to 1440 minutes.
pub fn idle_from_value(v: &IdleValue) -> Result<Option<Duration>, String> {
    match v {
        IdleValue::Minutes(0) => Ok(None),
        IdleValue::Minutes(n) if (1..=MAX_IDLE_MINUTES as i64).contains(n) => {
            Ok(Some(Duration::from_secs(*n as u64 * 60)))
        }
        IdleValue::Minutes(n) => Err(format!(
            "[limits] idle_minutes = {n} is not between 1 and {MAX_IDLE_MINUTES} (0 or \"off\" turns it off)"
        )),
        IdleValue::Word(w) if w.trim().eq_ignore_ascii_case("off") => Ok(None),
        IdleValue::Word(w) => Err(format!(
            "[limits] idle_minutes = {w:?} is not a number of minutes or \"off\""
        )),
    }
}

/// What follows `/limit idle`: `<N>m` or a bare `<N>` (minutes, 1 to
/// 1440) gives `Some`, `off` gives `None`; anything else is the usage
/// line.
pub fn parse_idle_arg(arg: &str) -> Result<Option<Duration>, String> {
    let usage = || "limit: /limit idle <N>m (1 to 1440) or /limit idle off".to_string();
    let t = arg.trim().to_ascii_lowercase();
    if t == "off" {
        return Ok(None);
    }
    let digits = t.strip_suffix('m').unwrap_or(&t);
    let n: u64 = digits.trim().parse().map_err(|_| usage())?;
    if !(1..=MAX_IDLE_MINUTES).contains(&n) {
        return Err(usage());
    }
    Ok(Some(Duration::from_secs(n * 60)))
}

/// `[limits] idle_minutes` in `config_text`: how long an unattended task
/// or a sub-agent may show no activity before it is stopped. Unset is
/// [`DEFAULT_IDLE_MINUTES`]; `None` is never.
pub fn idle_limit_from_toml(config_text: &str) -> Result<Option<Duration>, String> {
    let default = Some(Duration::from_secs(DEFAULT_IDLE_MINUTES * 60));
    let t: toml::Table = config_text.parse().map_err(|e| format!("{e}"))?;
    let Some(table) = t.get("limits") else {
        return Ok(default);
    };
    let cfg: LimitsConfig = table
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| format!("[limits]: {}", e.message()))?;
    match cfg.idle_minutes {
        None => Ok(default),
        Some(v) => idle_from_value(&v),
    }
}

impl LimitsConfig {
    pub(crate) fn is_unset(&self) -> bool {
        self.resume_on_reset.is_none()
            && self.resume_wait_max.is_none()
            && self.call_deadline_s.is_none()
            && self.idle_minutes.is_none()
            && self.jobs.is_none()
    }
}

/// The default `[limits] jobs`.
pub const DEFAULT_JOBS: usize = 8;
/// The largest `[limits] jobs`.
pub const MAX_JOBS: usize = 64;

/// `[limits] jobs` in `config_text` (the user config): how many jobs one
/// session may run at once. Unset or unreadable is [`DEFAULT_JOBS`]; a
/// value is held to 1 to [`MAX_JOBS`].
pub fn jobs_from_toml(config_text: &str) -> usize {
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| t.get("limits")?.get("jobs")?.as_integer())
        .map_or(DEFAULT_JOBS, |n| n.clamp(1, MAX_JOBS as i64) as usize)
}

/// `[limits] call_deadline_s` in `config_text`: the ceiling on one model
/// call. `None` when unset; an error for 0 or a bad value.
pub fn call_deadline_from_toml(config_text: &str) -> Result<Option<Duration>, String> {
    let t: toml::Table = config_text.parse().map_err(|e| format!("{e}"))?;
    let Some(table) = t.get("limits") else {
        return Ok(None);
    };
    let cfg: LimitsConfig = table
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| format!("[limits]: {}", e.message()))?;
    match cfg.call_deadline_s {
        Some(0) => Err("[limits] call_deadline_s must be at least 1".to_string()),
        Some(s) => Ok(Some(Duration::from_secs(s))),
        None => Ok(None),
    }
}

/// The call ceiling in force: the user's, lowered by the repository
/// policy's `[limits] call_deadline_s` (a policy can only lower it).
pub fn effective_call_deadline(user: Option<Duration>, policy_s: Option<u64>) -> Option<Duration> {
    let policy = policy_s.filter(|s| *s > 0).map(Duration::from_secs);
    match (user, policy) {
        (Some(u), Some(p)) => Some(u.min(p)),
        (u, p) => u.or(p),
    }
}

/// How the turn loop waits out a usage limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitWait {
    /// Off: a usage limit fails the turn.
    pub enabled: bool,
    /// The cap on one wait, reset time or not.
    pub max_wait: Duration,
    /// The interval between tries when no reset time is known.
    pub retry_every: Duration,
    /// The most jitter added after a known reset time.
    pub jitter_max: Duration,
    /// The shortest wait for a known reset time ([`MIN_RESET_WAIT`]).
    pub min_reset_wait: Duration,
}

impl Default for LimitWait {
    fn default() -> Self {
        LimitWait {
            enabled: true,
            max_wait: DEFAULT_WAIT_MAX,
            retry_every: DEFAULT_RETRY_EVERY,
            jitter_max: DEFAULT_JITTER_MAX,
            min_reset_wait: MIN_RESET_WAIT,
        }
    }
}

impl LimitWait {
    /// The settings `[limits]` in `config_text` gives; an error names a
    /// bad key or value.
    pub fn from_toml(config_text: &str) -> Result<LimitWait, String> {
        let t: toml::Table = config_text.parse().map_err(|e| format!("{e}"))?;
        let Some(table) = t.get("limits") else {
            return Ok(LimitWait::default());
        };
        let cfg: LimitsConfig = table
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| format!("[limits]: {}", e.message()))?;
        let mut w = LimitWait::default();
        if let Some(on) = cfg.resume_on_reset {
            w.enabled = on;
        }
        if let Some(text) = cfg.resume_wait_max {
            w.max_wait = parse_span(&text).ok_or_else(|| {
                format!("[limits] resume_wait_max: {text} is not a time such as 6h, 90m or 45s")
            })?;
        }
        Ok(w)
    }
}

/// `6h`, `90m`, `90min`, `45s`, `1h30m`: a time span, never zero; `None`
/// when it does not read as one.
pub fn parse_span(text: &str) -> Option<Duration> {
    let t = text.trim().to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    let mut total: u64 = 0;
    let mut num = String::new();
    let mut unit = String::new();
    let mut flush = |num: &mut String, unit: &mut String| -> Option<()> {
        let n: u64 = num.parse().ok()?;
        let mult = match unit.as_str() {
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(mult)?)?;
        num.clear();
        unit.clear();
        Some(())
    };
    for c in t.chars() {
        if c.is_ascii_digit() {
            if !unit.is_empty() {
                flush(&mut num, &mut unit)?;
            }
            num.push(c);
        } else if c.is_ascii_alphabetic() {
            if num.is_empty() {
                return None;
            }
            unit.push(c);
        } else if !c.is_whitespace() {
            return None;
        }
    }
    if num.is_empty() || unit.is_empty() {
        return None;
    }
    flush(&mut num, &mut unit)?;
    (total > 0).then(|| Duration::from_secs(total))
}

/// `42 min`, `2 s`, `3 h 5 min`: how long a wait lasted or the next try
/// is away.
pub fn span_word(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else if s < 120 * 60 {
        format!("{} min", s / 60)
    } else {
        let m = (s / 60) % 60;
        if m == 0 {
            format!("{} h", s / 3600)
        } else {
            format!("{} h {m} min", s / 3600)
        }
    }
}

/// `HH:MM` of `at` in local time.
pub fn clock(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%H:%M").to_string()
}

/// The waiting line with a known reset time: `waiting for the limit to
/// reset · resumes at HH:MM · Esc stops waiting`.
pub fn reset_line(until: DateTime<Utc>) -> String {
    format!(
        "waiting for the limit to reset · resumes at {} · Esc stops waiting",
        clock(until)
    )
}

/// The waiting line without one: `waiting for the limit to clear · tried
/// N times · next in 5 min`.
pub fn clear_line(tries: u32, next: Duration) -> String {
    let times = if tries == 1 { "time" } else { "times" };
    format!(
        "waiting for the limit to clear · tried {tries} {times} · next in {}",
        span_word(next)
    )
}

/// The `LimitWait` event's reason with a reset time.
pub const REASON_RESET: &str = "the provider gave a reset time";
/// The `LimitWait` event's reason without one.
pub const REASON_UNKNOWN: &str = "no reset time · trying again at intervals";

/// The flag when the call went through again: `resumed after a limit ·
/// waited 42 min`.
pub fn resumed_flag(waited: Duration) -> String {
    format!("resumed after a limit · waited {}", span_word(waited))
}

/// The flag when the user stopped the wait.
pub fn stopped_flag(waited: Duration) -> String {
    format!("stopped waiting for a limit · waited {}", span_word(waited))
}

/// The flag when the cap ran out.
pub fn gave_up_flag(waited: Duration) -> String {
    format!("gave up waiting for a limit · waited {}", span_word(waited))
}

/// The note when the reset is further away than the cap allows.
pub fn past_cap_line(until: DateTime<Utc>, cap: Duration) -> String {
    format!(
        "the limit resets at {}, past the wait cap of {} · [limits] resume_wait_max",
        clock(until),
        span_word(cap)
    )
}

/// The governance column's line for children waiting.
pub fn children_waiting_line(n: usize) -> String {
    if n == 1 {
        "1 child waiting for a limit".to_string()
    } else {
        format!("{n} children waiting for a limit")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_deadline_s_is_read_and_a_policy_may_only_lower_it() {
        let text = "[limits]\nresume_on_reset = true\ncall_deadline_s = 7200\n";
        assert!(LimitWait::from_toml(text).is_ok());
        assert_eq!(
            call_deadline_from_toml(text),
            Ok(Some(Duration::from_secs(7200)))
        );
        assert_eq!(call_deadline_from_toml(""), Ok(None));
        assert!(call_deadline_from_toml("[limits]\ncall_deadline_s = 0\n").is_err());
        let user = Some(Duration::from_secs(7200));
        assert_eq!(
            effective_call_deadline(user, Some(600)),
            Some(Duration::from_secs(600))
        );
        assert_eq!(effective_call_deadline(user, Some(9_000)), user);
        assert_eq!(
            effective_call_deadline(None, Some(600)),
            Some(Duration::from_secs(600))
        );
        assert_eq!(effective_call_deadline(None, None), None);
    }

    #[test]
    fn jobs_defaults_to_8_and_is_bounded() {
        assert_eq!(jobs_from_toml(""), DEFAULT_JOBS);
        assert_eq!(jobs_from_toml("[limits]\njobs = 3\n"), 3);
        assert_eq!(jobs_from_toml("[limits]\njobs = 0\n"), 1);
        assert_eq!(jobs_from_toml("[limits]\njobs = 1000\n"), MAX_JOBS);
        let cfg: LimitsConfig = toml::from_str("jobs = 4\n").unwrap();
        assert_eq!(cfg.jobs, Some(4));
    }

    #[test]
    fn idle_minutes_defaults_to_15_and_is_bounded() {
        let min = |n: u64| Some(Duration::from_secs(n * 60));
        assert_eq!(idle_limit_from_toml(""), Ok(min(15)));
        assert_eq!(
            idle_limit_from_toml("[limits]\nidle_minutes = 5\n"),
            Ok(min(5))
        );
        assert_eq!(
            idle_limit_from_toml("[limits]\nidle_minutes = 1440\n"),
            Ok(min(1440))
        );
        assert_eq!(
            idle_limit_from_toml("[limits]\nidle_minutes = 0\n"),
            Ok(None)
        );
        assert_eq!(
            idle_limit_from_toml("[limits]\nidle_minutes = \"off\"\n"),
            Ok(None)
        );
        for bad in ["1441", "-3", "\"soon\""] {
            let text = format!("[limits]\nidle_minutes = {bad}\n");
            assert!(idle_limit_from_toml(&text).is_err(), "{bad}");
        }
        assert_eq!(parse_idle_arg("20m"), Ok(min(20)));
        assert_eq!(parse_idle_arg("off"), Ok(None));
        assert!(parse_idle_arg("0m").is_err());
        assert!(parse_idle_arg("1441m").is_err());
        assert!(parse_idle_arg("soon").is_err());
    }

    #[test]
    fn spans_parse_and_read_back() {
        assert_eq!(parse_span("6h"), Some(Duration::from_secs(21_600)));
        assert_eq!(parse_span("90m"), Some(Duration::from_secs(5_400)));
        assert_eq!(parse_span("90 min"), Some(Duration::from_secs(5_400)));
        assert_eq!(parse_span("1h30m"), Some(Duration::from_secs(5_400)));
        assert_eq!(parse_span("45s"), Some(Duration::from_secs(45)));
        for bad in ["", "6", "h", "0h", "-1h", "6x", "6h!", "1.5h"] {
            assert_eq!(parse_span(bad), None, "{bad}");
        }
        assert_eq!(span_word(Duration::from_secs(2)), "2 s");
        assert_eq!(span_word(Duration::from_secs(42 * 60)), "42 min");
        assert_eq!(span_word(Duration::from_secs(6 * 3600)), "6 h");
        assert_eq!(span_word(Duration::from_secs(3 * 3600 + 300)), "3 h 5 min");
    }

    #[test]
    fn the_config_turns_it_off_and_sets_the_cap() {
        assert_eq!(LimitWait::from_toml("").unwrap(), LimitWait::default());
        let w =
            LimitWait::from_toml("[limits]\nresume_on_reset = false\nresume_wait_max = \"2h\"\n")
                .unwrap();
        assert!(!w.enabled);
        assert_eq!(w.max_wait, Duration::from_secs(7200));
        assert!(LimitWait::from_toml("[limits]\nresume_wait_max = \"soon\"\n").is_err());
        assert!(LimitWait::from_toml("[limits]\nnope = 1\n").is_err());
    }

    #[test]
    fn the_waiting_lines() {
        assert_eq!(
            clear_line(3, Duration::from_secs(300)),
            "waiting for the limit to clear · tried 3 times · next in 5 min"
        );
        assert_eq!(
            clear_line(1, Duration::from_secs(300)),
            "waiting for the limit to clear · tried 1 time · next in 5 min"
        );
        let at = Utc::now();
        assert_eq!(
            reset_line(at),
            format!(
                "waiting for the limit to reset · resumes at {} · Esc stops waiting",
                clock(at)
            )
        );
        assert_eq!(
            resumed_flag(Duration::from_secs(42 * 60)),
            "resumed after a limit · waited 42 min"
        );
        assert_eq!(children_waiting_line(1), "1 child waiting for a limit");
        assert_eq!(children_waiting_line(2), "2 children waiting for a limit");
    }
}
