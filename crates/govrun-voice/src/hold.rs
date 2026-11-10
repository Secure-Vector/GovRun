//! A held Space told apart from typed spaces. Most terminals send no key
//! release, so a hold shows only as the keyboard's repeats: one press,
//! a pause (the system's repeat delay), then presses close together.
//! The first press always types a space; recording starts only after the
//! repeats prove the key is held, and the spaces typed meanwhile are
//! taken back. Typing text never starts it: any other key resets it.

use std::time::{Duration, Instant};

/// The longest wait for the first repeat (the system's repeat delay; on
/// macOS its slowest setting is about two seconds).
pub const FIRST_GAP: Duration = Duration::from_millis(2100);
/// The longest gap between two later repeats.
pub const REPEAT_GAP: Duration = Duration::from_millis(120);
/// Rapid repeats seen (after the first) before recording starts.
pub const RAPID_REPEATS: u32 = 3;
/// No Space for this long while recording: the key was let go.
pub const RELEASE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// Spaces typed so far (`typed`), rapid repeats seen (`rapid`).
    Warmup {
        last: Instant,
        typed: usize,
        rapid: u32,
    },
    Recording {
        last: Instant,
    },
}

/// What one Space press does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Type a space as usual (a tap, or the first press of a hold).
    Type,
    /// Type a space as usual; a hold may be starting (`keep holding`).
    Warmup,
    /// The key is held: take back the `remove` spaces typed for it and
    /// start recording. This press types nothing.
    Start { remove: usize },
    /// Still held while recording: nothing typed.
    Keep,
}

/// What time alone does ([`HoldDetector::tick`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// A warmup ended without a hold: the spaces stay as typed.
    Settled,
    /// Recording, and no Space for [`RELEASE`]: stop.
    Released,
}

/// The hold state machine: fed Space presses and the clock, it says what
/// each press does and when a hold ends. Pure: no terminal, no audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldDetector {
    state: State,
}

impl Default for HoldDetector {
    fn default() -> Self {
        HoldDetector { state: State::Idle }
    }
}

impl HoldDetector {
    /// One Space press at `now`.
    pub fn space(&mut self, now: Instant) -> Step {
        match self.state {
            State::Idle => {
                self.state = State::Warmup {
                    last: now,
                    typed: 1,
                    rapid: 0,
                };
                Step::Type
            }
            State::Warmup { last, typed, rapid } => {
                let gap = now.saturating_duration_since(last);
                if gap > Self::allowed(typed) {
                    // Too slow for a repeat: a fresh press.
                    self.state = State::Warmup {
                        last: now,
                        typed: 1,
                        rapid: 0,
                    };
                    return Step::Type;
                }
                let rapid = if typed >= 2 { rapid + 1 } else { rapid };
                if rapid >= RAPID_REPEATS {
                    self.state = State::Recording { last: now };
                    return Step::Start { remove: typed };
                }
                self.state = State::Warmup {
                    last: now,
                    typed: typed + 1,
                    rapid,
                };
                Step::Warmup
            }
            State::Recording { .. } => {
                self.state = State::Recording { last: now };
                Step::Keep
            }
        }
    }

    /// The gap allowed before the next repeat, `typed` spaces in.
    fn allowed(typed: usize) -> Duration {
        if typed <= 1 { FIRST_GAP } else { REPEAT_GAP }
    }

    /// Any other key: a warmup is over (its spaces stay typed). A
    /// recording is the caller's to stop or keep.
    pub fn other(&mut self) {
        if matches!(self.state, State::Warmup { .. }) {
            self.state = State::Idle;
        }
    }

    /// Time passing at `now`.
    pub fn tick(&mut self, now: Instant) -> Option<Tick> {
        match self.state {
            State::Warmup { last, typed, .. }
                if now.saturating_duration_since(last) > Self::allowed(typed) =>
            {
                self.state = State::Idle;
                Some(Tick::Settled)
            }
            State::Recording { last } if now.saturating_duration_since(last) >= RELEASE => {
                self.state = State::Idle;
                Some(Tick::Released)
            }
            _ => None,
        }
    }

    /// Back to idle (a stop, a cancel, voice turned off).
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }

    pub fn recording(&self) -> bool {
        matches!(self.state, State::Recording { .. })
    }

    /// A hold may be starting: at least one repeat seen.
    pub fn warming(&self) -> bool {
        matches!(self.state, State::Warmup { typed, .. } if typed >= 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_millis(n)
    }

    #[test]
    fn a_single_tap_types_a_space_and_settles() {
        let t0 = Instant::now();
        let mut h = HoldDetector::default();
        assert_eq!(h.space(t0), Step::Type);
        assert!(!h.warming() && !h.recording());
        assert_eq!(h.tick(ms(t0, 2000)), None);
        assert_eq!(h.tick(ms(t0, 2200)), Some(Tick::Settled));
        assert_eq!(h.tick(ms(t0, 3000)), None);
    }

    #[test]
    fn normal_typing_never_records() {
        let t0 = Instant::now();
        let mut h = HoldDetector::default();
        // "a b c d": a space, a letter, a space, fast.
        for i in 0..20 {
            assert_eq!(h.space(ms(t0, i * 60)), Step::Type);
            h.other();
            assert!(!h.recording());
        }
        // Two spaces in a row, typed quickly, then a letter.
        let t1 = ms(t0, 5000);
        assert_eq!(h.space(t1), Step::Type);
        assert_eq!(h.space(ms(t1, 150)), Step::Warmup);
        h.other();
        assert_eq!(h.space(ms(t1, 260)), Step::Type);
        assert!(!h.recording());
        // Spaces tapped slowly, one after another: never a recording.
        let t2 = ms(t0, 9000);
        for i in 0..6 {
            let s = h.space(ms(t2, i * 400));
            assert!(matches!(s, Step::Type | Step::Warmup), "{i}");
            assert!(!h.recording());
        }
        for i in 0..6 {
            let s = h.space(ms(t2, 5000 + i * 2200));
            assert_eq!(s, Step::Type, "{i}");
        }
    }

    #[test]
    fn a_hold_warms_up_records_and_stops_after_the_release_gap() {
        let t0 = Instant::now();
        let mut h = HoldDetector::default();
        assert_eq!(h.space(t0), Step::Type);
        // The system's repeat delay, then repeats every 80 ms.
        assert_eq!(h.space(ms(t0, 500)), Step::Warmup);
        assert!(h.warming());
        assert_eq!(h.space(ms(t0, 580)), Step::Warmup);
        assert_eq!(h.space(ms(t0, 660)), Step::Warmup);
        // The warmup typed four spaces: all four come back.
        assert_eq!(h.space(ms(t0, 740)), Step::Start { remove: 4 });
        assert!(h.recording());
        for i in 1..20 {
            assert_eq!(h.space(ms(t0, 740 + i * 80)), Step::Keep);
            assert_eq!(h.tick(ms(t0, 780 + i * 80)), None);
        }
        let last = ms(t0, 740 + 19 * 80);
        assert_eq!(h.tick(last + Duration::from_millis(250)), None);
        assert_eq!(
            h.tick(last + Duration::from_millis(300)),
            Some(Tick::Released)
        );
        assert!(!h.recording());
        // Idle again: the next press types.
        assert_eq!(h.space(last + Duration::from_secs(1)), Step::Type);
    }

    /// Spaces tapped by hand, fast (140 ms apart): never a recording.
    #[test]
    fn five_fast_taps_never_record() {
        let t0 = Instant::now();
        let mut h = HoldDetector::default();
        for i in 0..5 {
            let s = h.space(ms(t0, i * 140));
            assert!(matches!(s, Step::Type | Step::Warmup), "{i}: {s:?}");
            assert!(!h.recording(), "{i}");
        }
    }

    #[test]
    fn a_slow_repeat_starts_over() {
        let t0 = Instant::now();
        let mut h = HoldDetector::default();
        h.space(t0);
        assert_eq!(h.space(ms(t0, 400)), Step::Warmup);
        // 200 ms is too slow for a repeat after the first.
        assert_eq!(h.space(ms(t0, 600)), Step::Type);
        assert!(!h.warming());
        assert_eq!(h.tick(ms(t0, 2800)), Some(Tick::Settled));
    }
}
