//! Words while you talk: what to decode and when. While recording, the
//! audio captured so far is decoded about every [`PARTIAL_EVERY`] and
//! shown dimmed (a partial, replaced each time). Whisper reads at most
//! 30 seconds, so once the audio not yet committed passes
//! [`COMMIT_AFTER`] it is cut at its quietest moment near the end, that
//! piece decoded for good (committed), and the rest carries on. On stop,
//! one last decode of what is left starts at once; a decode still running
//! then is stale and its words are dropped. While recording, never two
//! decodes at once. Pure:
//! positions are in samples at [`crate::engine::RATE`]; the caller owns
//! the audio, the threads and the engine.

use std::time::{Duration, Instant};

use crate::engine::{RATE, SPEECH_RMS, rms};

/// How often a partial is decoded while recording.
pub const PARTIAL_EVERY: Duration = Duration::from_millis(700);
/// The first partial is due this soon after recording starts.
pub const FIRST_PARTIAL: Duration = Duration::from_millis(400);
/// Uncommitted audio past this is cut and committed.
pub const COMMIT_AFTER: usize = 20 * RATE as usize;
/// The cut is looked for in this much audio at the end.
pub const CUT_SEARCH: usize = 5 * RATE as usize;
/// The cut's frame: the quietest stretch of this length.
pub const CUT_FRAME: usize = (RATE / 5) as usize;
/// Less audio than this gets no partial yet.
pub const MIN_PARTIAL: usize = (RATE / 2) as usize;

/// What a decode is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The words so far, shown dimmed and replaced by the next.
    Partial,
    /// A piece cut off for good: its words are kept.
    Commit,
    /// What is left when the recording stopped.
    Final,
}

/// One decode: `kind`, over the samples `start..end`; `seq` tells a
/// stale one from the current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
    pub seq: u64,
}

/// One recording's live transcription.
#[derive(Debug, Clone, Default)]
pub struct Live {
    /// The committed words, in order.
    committed: String,
    /// Where the uncommitted audio starts.
    at: usize,
    partial: Option<String>,
    /// The decode running now: its kind and `seq`.
    running: Option<(Kind, u64)>,
    seq: u64,
    started: Option<Instant>,
    last: Option<Instant>,
    /// Stopped, with this many samples in all: the final decode is due.
    stopping: Option<usize>,
    done: bool,
}

/// Where to cut `audio` (the uncommitted part): the middle of its
/// quietest [`CUT_FRAME`] within the last [`CUT_SEARCH`] samples.
pub fn cut_point(audio: &[f32]) -> usize {
    let n = audio.len();
    if n <= CUT_FRAME {
        return n;
    }
    let from = n.saturating_sub(CUT_SEARCH);
    let step = CUT_FRAME / 4;
    let mut best = (f32::MAX, n);
    let mut i = from;
    while i + CUT_FRAME <= n {
        let e = rms(&audio[i..i + CUT_FRAME]);
        if e < best.0 {
            best = (e, i + CUT_FRAME / 2);
        }
        i += step;
    }
    best.1
}

/// Some 100 ms of `audio` is loud enough to be speech: before that, a
/// partial would only show what Whisper makes up for silence ("you").
pub fn has_speech(audio: &[f32]) -> bool {
    audio
        .chunks((RATE / 10) as usize)
        .any(|c| rms(c) > SPEECH_RMS)
}

impl Live {
    /// Recording began at `now`: the first partial is due
    /// [`FIRST_PARTIAL`] later.
    pub fn start(&mut self, now: Instant) {
        self.started = Some(now);
    }

    /// A partial or a commit may start now.
    pub fn due(&self, now: Instant) -> bool {
        let gap = |t: Option<Instant>, d: Duration| {
            t.is_none_or(|t| now.saturating_duration_since(t) >= d)
        };
        self.running.is_none()
            && self.stopping.is_none()
            && match self.last {
                Some(_) => gap(self.last, PARTIAL_EVERY),
                None => gap(self.started, FIRST_PARTIAL),
            }
    }

    fn job(&mut self, kind: Kind, start: usize, end: usize) -> Job {
        self.seq += 1;
        self.running = Some((kind, self.seq));
        Job {
            kind,
            start,
            end,
            seq: self.seq,
        }
    }

    /// The running decode is a partial.
    pub fn partial_running(&self) -> bool {
        matches!(self.running, Some((Kind::Partial, _)))
    }

    /// The next decode while recording, given the uncommitted audio (from
    /// [`Live::committed_at`]); `None` when one runs, it is too soon or
    /// there is too little audio.
    pub fn plan(&mut self, now: Instant, uncommitted: &[f32]) -> Option<Job> {
        if !self.due(now) {
            return None;
        }
        let n = uncommitted.len();
        let (kind, len) = if n > COMMIT_AFTER {
            (Kind::Commit, cut_point(uncommitted))
        } else if n >= MIN_PARTIAL && has_speech(uncommitted) {
            (Kind::Partial, n)
        } else {
            return None;
        };
        self.last = Some(now);
        Some(self.job(kind, self.at, self.at + len))
    }

    /// Where the uncommitted audio starts.
    pub fn committed_at(&self) -> usize {
        self.at
    }

    /// The recording stopped with `total` samples: the final decode over
    /// everything not committed, at once. A decode still running is stale
    /// from here (its words are dropped).
    pub fn stop(&mut self, total: usize) -> Job {
        self.stopping = Some(total);
        let at = self.at;
        self.job(Kind::Final, at, total.max(at))
    }

    /// `job` decoded to `words`; a stale job changes nothing.
    pub fn finished(&mut self, job: Job, words: Option<String>) {
        if self.running.map(|(_, seq)| seq) != Some(job.seq) {
            return;
        }
        self.running = None;
        match job.kind {
            Kind::Partial => self.partial = words,
            Kind::Commit | Kind::Final => {
                if let Some(w) = words {
                    self.committed = crate::text::append(&self.committed, &w);
                }
                self.at = job.end;
                self.partial = None;
                if job.kind == Kind::Final {
                    self.done = true;
                }
            }
        }
    }

    /// The latest partial.
    pub fn partial(&self) -> Option<&str> {
        self.partial.as_deref()
    }

    /// Every committed word so far (after the final, the whole take).
    pub fn committed(&self) -> &str {
        &self.committed
    }

    /// A decode runs.
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// The final decode is in.
    pub fn done(&self) -> bool {
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn ms(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_millis(n)
    }

    #[test]
    fn a_partial_replaces_the_one_before() {
        let t0 = Instant::now();
        let mut l = Live::default();
        let audio = vec![0.1f32; RATE as usize];
        let j = l.plan(t0, &audio).unwrap();
        assert_eq!(j.kind, Kind::Partial);
        // One at a time, and not again too soon.
        assert!(l.plan(ms(t0, 800), &audio).is_none());
        l.finished(j, Some("run the".into()));
        assert!(l.plan(ms(t0, 300), &audio).is_none());
        let j = l.plan(ms(t0, 800), &audio).unwrap();
        l.finished(j, Some("run the tests".into()));
        assert_eq!(l.partial(), Some("run the tests"));
        assert_eq!(l.committed(), "");
        // Too little audio, or only silence: no partial.
        let mut l = Live::default();
        assert!(l.plan(t0, &audio[..100]).is_none());
        assert!(l.plan(t0, &[0.001f32; 2 * RATE as usize]).is_none());
        assert!(l.due(t0));
        // The first partial comes soon after the start, then the gap.
        let mut l = Live::default();
        l.start(t0);
        assert!(!l.due(ms(t0, 300)));
        let j = l.plan(ms(t0, 400), &audio).unwrap();
        l.finished(j, None);
        assert!(!l.due(ms(t0, 900)));
        assert!(l.due(ms(t0, 1100)));
    }

    #[test]
    fn long_audio_is_committed_at_its_quietest_frame() {
        let t0 = Instant::now();
        let mut l = Live::default();
        let r = RATE as usize;
        let mut audio = vec![0.3f32; 21 * r];
        // A pause at 18.5 s.
        let quiet = 18 * r + r / 2;
        audio[quiet..quiet + CUT_FRAME].fill(0.0);
        let j = l.plan(t0, &audio).unwrap();
        assert_eq!(j.kind, Kind::Commit);
        assert!(j.end > quiet && j.end < quiet + CUT_FRAME, "{}", j.end);
        l.finished(j, Some("first part.".into()));
        assert_eq!(l.committed(), "first part.");
        assert_eq!(l.committed_at(), j.end);
        assert_eq!(l.partial(), None);
        // The rest goes on as partials from the cut.
        let rest = &audio[j.end..];
        let k = l.plan(ms(t0, 800), rest).unwrap();
        assert_eq!((k.kind, k.start), (Kind::Partial, j.end));
    }

    #[test]
    fn the_final_starts_at_once_and_the_running_partial_goes_stale() {
        let t0 = Instant::now();
        let mut l = Live::default();
        let audio = vec![0.1f32; RATE as usize];
        let j = l.plan(t0, &audio).unwrap();
        l.finished(j, Some("run".into()));
        assert_eq!(l.partial(), Some("run"));
        let j = l.plan(ms(t0, 800), &audio).unwrap();
        assert!(l.partial_running());
        // Stopped while a partial decodes: the final starts now.
        let f = l.stop(2 * RATE as usize);
        assert_eq!(f.kind, Kind::Final);
        assert_eq!((f.start, f.end), (0, 2 * RATE as usize));
        // The partial's late words change nothing.
        l.finished(j, Some("stale".into()));
        assert_eq!(l.partial(), Some("run"));
        assert!(!l.done());
        assert!(!l.due(ms(t0, 5000)));
        l.finished(f, Some("run the tests".into()));
        assert!(l.done());
        assert_eq!(l.committed(), "run the tests");
        assert_eq!(l.partial(), None);
    }

    /// A fake engine that takes 60 ms per decode, driven the way the
    /// harness drives it: never two decodes at once.
    #[test]
    fn decodes_never_overlap_with_a_slow_engine() {
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<(Job, Option<String>)>();
        let mut l = Live::default();
        let start = Instant::now();
        let mut jobs = 0;
        let mut total = 0usize;
        let spawn = |j: Job| {
            let (running, most, tx) = (running.clone(), most.clone(), tx.clone());
            std::thread::spawn(move || {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(60));
                running.fetch_sub(1, Ordering::SeqCst);
                let _ = tx.send((j, Some("word".into())));
            });
        };
        // Audio grows 16 ms of samples a tick; ticks every 2 ms (time is
        // sped up: the gap is checked against a fake clock).
        for tick in 0..400u64 {
            total += 256 * 40;
            let fake = start + PARTIAL_EVERY * (tick as u32) / 4;
            let rest = vec![0.2f32; total - l.committed_at()];
            if let Some(j) = l.plan(fake, &rest) {
                jobs += 1;
                spawn(j);
            }
            while let Ok((j, w)) = rx.try_recv() {
                l.finished(j, w);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Recording: never more than one at a time.
        assert_eq!(most.load(Ordering::SeqCst), 1);
        spawn(l.stop(total));
        while !l.done() {
            let (j, w) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            l.finished(j, w);
        }
        assert!(jobs > 3, "{jobs}");
        assert!(!l.committed().is_empty());
    }
}
