//! Prompt-cache numbers for the session: how much of the input the
//! provider read from its cache and what that saved, from the catalog's
//! input and cache-read prices.

use govrun_provider::{ModelInfo, Usage};

/// Cache counters over the session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Input tokens read from the cache.
    pub cache_read: u64,
    /// Input tokens written to the cache.
    pub cache_write: u64,
    /// Input tokens neither read from nor written to the cache.
    pub uncached: u64,
    /// What the cache reads saved against the full input price.
    pub saved_micro_usd: u64,
    /// Responses counted.
    pub responses: u32,
}

fn k(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else {
        format!("{}k", (n + 500) / 1_000)
    }
}

impl CacheStats {
    /// Adds one response's usage.
    pub fn add(&mut self, u: Usage, model: &ModelInfo) {
        self.cache_read += u64::from(u.cache_read);
        self.cache_write += u64::from(u.cache_write);
        self.uncached += u64::from(u.input);
        let per_token = (model.input_per_mtok - model.cache_read_per_mtok).max(0.0);
        self.saved_micro_usd += (f64::from(u.cache_read) * per_token).round() as u64;
        self.responses += 1;
    }

    /// Share of the input read from the cache (reads over reads plus
    /// uncached input); `None` before the first response.
    pub fn pct(&self) -> Option<u8> {
        if self.responses == 0 {
            return None;
        }
        let total = self.cache_read + self.uncached;
        if total == 0 {
            return Some(0);
        }
        Some(((self.cache_read * 100 + total / 2) / total).min(100) as u8)
    }

    /// `cache 82%`, or `cache –` before the first response.
    pub fn status(&self) -> String {
        match self.pct() {
            Some(p) => format!("cache {p}%"),
            None => "cache –".to_string(),
        }
    }

    /// `cache reads 412k · writes 38k · saved ≈ $0.91`
    pub fn drawer(&self) -> String {
        format!(
            "cache reads {} · writes {} · saved ≈ ${:.2}",
            k(self.cache_read),
            k(self.cache_write),
            self.saved_micro_usd as f64 / 1_000_000.0
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_provider::Catalog;

    #[test]
    fn percentage_and_savings_follow_the_catalog() {
        let m = Catalog::bundled().get("claude-sonnet-5").unwrap().clone();
        let mut c = CacheStats::default();
        assert_eq!(c.status(), "cache –");
        c.add(
            Usage {
                input: 90_000,
                output: 100,
                cache_read: 412_000,
                cache_write: 38_000,
            },
            &m,
        );
        assert_eq!(c.pct(), Some(82));
        assert_eq!(c.status(), "cache 82%");
        // 412k × ($2.00 − $0.20) per million tokens.
        assert_eq!(c.saved_micro_usd, 741_600);
        assert_eq!(c.drawer(), "cache reads 412k · writes 38k · saved ≈ $0.74");
    }
}
