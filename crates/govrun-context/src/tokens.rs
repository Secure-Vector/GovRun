//! Token counting: a character heuristic, recalibrated from provider usage.

/// Counts tokens in a piece of text.
pub trait TokenCounter: Send + Sync {
    fn count(&self, text: &str) -> u32;
}

/// ceil(chars / 3.5). Close enough to plan with; `Recalibrate` corrects it
/// against what the provider actually reports.
#[derive(Debug, Default, Clone, Copy)]
pub struct Heuristic;

impl TokenCounter for Heuristic {
    fn count(&self, text: &str) -> u32 {
        let chars = text.chars().count() as u64;
        // ceil(chars / 3.5) == ceil(2 * chars / 7), in integers.
        u32::try_from((2 * chars).div_ceil(7)).unwrap_or(u32::MAX)
    }
}

/// Lowest and highest correction factor.
pub const FACTOR_MIN: f64 = 0.5;
pub const FACTOR_MAX: f64 = 2.0;

/// Scales another counter by a correction factor learned from usage.
pub struct Recalibrate<C = Heuristic> {
    inner: C,
    factor: f64,
}

impl<C> std::fmt::Debug for Recalibrate<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recalibrate")
            .field("factor", &self.factor)
            .finish()
    }
}

fn ratio(reported_input: u32, estimated: u32) -> f64 {
    if estimated == 0 || reported_input == 0 {
        1.0
    } else {
        f64::from(reported_input) / f64::from(estimated)
    }
}

impl Recalibrate<Heuristic> {
    /// A heuristic counter scaled by `reported_input / estimated`, clamped to
    /// 0.5..=2.0. `reported_input` is the provider's full input count for a
    /// call (uncached plus cache reads plus cache writes); `estimated` is what
    /// the ledger counted for the same request.
    pub fn from_usage(reported_input: u32, estimated: u32) -> Self {
        Self::new(Heuristic, ratio(reported_input, estimated))
    }
}

impl<C> Recalibrate<C> {
    pub fn new(inner: C, factor: f64) -> Self {
        Self {
            inner,
            factor: clamp(factor),
        }
    }

    pub fn factor(&self) -> f64 {
        self.factor
    }

    /// Fold in one more observation. The estimate was made with the current
    /// factor, so the new factor is the old one times the observed ratio.
    pub fn update(&mut self, reported_input: u32, estimated: u32) {
        self.factor = clamp(self.factor * ratio(reported_input, estimated));
    }

    /// Fold in one observation as an exponential moving average: the
    /// observed factor (`factor * reported / estimated`, since the estimate
    /// was made with the current factor) is clamped to 0.5..=2.0 first, so
    /// one absurd report moves the factor only part of the way, then
    /// blended in with weight `alpha`. Nothing changes when either count
    /// is zero.
    pub fn ema(&mut self, reported_input: u32, estimated: u32, alpha: f64) {
        if reported_input == 0 || estimated == 0 {
            return;
        }
        let observed = clamp(self.factor * ratio(reported_input, estimated));
        let alpha = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.factor = clamp((1.0 - alpha) * self.factor + alpha * observed);
    }

    /// Replace the factor (a resumed session starts from its saved one).
    pub fn set_factor(&mut self, factor: f64) {
        self.factor = clamp(factor);
    }
}

fn clamp(f: f64) -> f64 {
    if f.is_finite() {
        f.clamp(FACTOR_MIN, FACTOR_MAX)
    } else {
        1.0
    }
}

impl<C: TokenCounter> TokenCounter for Recalibrate<C> {
    fn count(&self, text: &str) -> u32 {
        let base = f64::from(self.inner.count(text));
        (base * self.factor).ceil() as u32
    }
}

impl<C: Clone> Clone for Recalibrate<C> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            factor: self.factor,
        }
    }
}

impl TokenCounter for std::sync::Arc<dyn TokenCounter> {
    fn count(&self, text: &str) -> u32 {
        (**self).count(text)
    }
}

impl TokenCounter for Box<dyn TokenCounter> {
    fn count(&self, text: &str) -> u32 {
        (**self).count(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heuristic_is_ceil_chars_over_3_5() {
        assert_eq!(Heuristic.count(""), 0);
        assert_eq!(Heuristic.count("a"), 1);
        assert_eq!(Heuristic.count("abcdefg"), 2); // 7 / 3.5
        assert_eq!(Heuristic.count("abcdefgh"), 3); // 8 / 3.5 = 2.29
        assert_eq!(Heuristic.count("ééé"), 1); // chars, not bytes
    }

    #[test]
    fn factor_is_clamped() {
        assert_eq!(Recalibrate::from_usage(1_000, 100).factor(), 2.0);
        assert_eq!(Recalibrate::from_usage(10, 100).factor(), 0.5);
        assert!((Recalibrate::from_usage(130, 100).factor() - 1.3).abs() < 1e-9);
        assert_eq!(Recalibrate::from_usage(5, 0).factor(), 1.0);
        let mut r = Recalibrate::from_usage(150, 100);
        r.update(300, 100);
        assert_eq!(r.factor(), 2.0);
        assert_eq!(Recalibrate::new(Heuristic, f64::NAN).factor(), 1.0);
    }

    #[test]
    fn ema_moves_part_of_the_way_and_clamps() {
        let mut r = Recalibrate::new(Heuristic, 1.0);
        r.ema(140, 100, 0.3);
        assert!((r.factor() - 1.12).abs() < 1e-9);
        r.ema(0, 100, 0.3);
        assert!((r.factor() - 1.12).abs() < 1e-9);
        let mut big = Recalibrate::new(Heuristic, 1.9);
        big.ema(1_000, 100, 1.0);
        assert_eq!(big.factor(), 2.0);
        big.set_factor(0.1);
        // One absurd report (4M for a 100k estimate) moves 1.0 to 1.3.
        let mut odd = Recalibrate::new(Heuristic, 1.0);
        odd.ema(4_000_000, 100_000, 0.3);
        assert!((odd.factor() - 1.3).abs() < 1e-9, "{}", odd.factor());
        assert_eq!(big.factor(), 0.5);
    }

    #[test]
    fn recalibrated_counts_scale() {
        let r = Recalibrate::from_usage(150, 100);
        assert_eq!(Heuristic.count("abcdefg"), 2);
        assert_eq!(r.count("abcdefg"), 3);
    }
}
