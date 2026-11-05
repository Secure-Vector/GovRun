//! The savings ledger: what a session did not spend, by source, from
//! counters the harness already keeps. Every line states its basis; no
//! figure is shown without one.
//!
//! Dollars are micro-dollars throughout. A source that knows its own
//! dollars (the prompt cache) gives them; every other source is priced at
//! the session model's input price, since what it saved is input that was
//! not sent.

use crate::event::{Event, EventKind};

/// Where a saving came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SavingSource {
    /// The context strategist's select, compress and isolate decisions.
    Strategist,
    /// Compaction folds (the soft cap, `/compact`, a strategist compact).
    Compaction,
    /// A precedent recall: past tasks' unchanged files not read again.
    Precedent,
    /// Prompt cache reads, billed at the cached price.
    Cache,
    /// A turn cut by the stuck rule or the tool call limit.
    Runaway,
}

impl SavingSource {
    /// Every source, in the order lines are shown.
    pub const ALL: [SavingSource; 5] = [
        SavingSource::Strategist,
        SavingSource::Compaction,
        SavingSource::Precedent,
        SavingSource::Cache,
        SavingSource::Runaway,
    ];

    fn index(self) -> usize {
        match self {
            SavingSource::Strategist => 0,
            SavingSource::Compaction => 1,
            SavingSource::Precedent => 2,
            SavingSource::Cache => 3,
            SavingSource::Runaway => 4,
        }
    }

    /// The key the audit's `Saved` row carries.
    pub fn key(self) -> &'static str {
        match self {
            SavingSource::Strategist => "strategist",
            SavingSource::Compaction => "compaction",
            SavingSource::Precedent => "precedent",
            SavingSource::Cache => "cache",
            SavingSource::Runaway => "runaway",
        }
    }

    /// The source for an audit key; `None` for one this build does not know.
    pub fn from_key(key: &str) -> Option<SavingSource> {
        SavingSource::ALL.into_iter().find(|s| s.key() == key)
    }

    /// The name a line starts with.
    pub fn label(self) -> &'static str {
        match self {
            SavingSource::Strategist => "context strategist",
            SavingSource::Compaction => "compaction",
            SavingSource::Precedent => "precedent",
            SavingSource::Cache => "prompt cache",
            SavingSource::Runaway => "runaway stops",
        }
    }

    /// What one count is: `decision` / `decisions`.
    fn unit(self, n: u32) -> &'static str {
        let one = n == 1;
        match self {
            SavingSource::Strategist if one => "decision",
            SavingSource::Strategist => "decisions",
            SavingSource::Compaction if one => "fold",
            SavingSource::Compaction => "folds",
            SavingSource::Precedent if one => "recall",
            SavingSource::Precedent => "recalls",
            SavingSource::Cache if one => "call",
            SavingSource::Cache => "calls",
            SavingSource::Runaway if one => "stop",
            SavingSource::Runaway => "stops",
        }
    }

    /// The basis of the figure, said on every line that shows it.
    pub fn basis(self) -> &'static str {
        match self {
            SavingSource::Strategist => "tokens not sent",
            SavingSource::Compaction => "tokens folded out of the context, counted once",
            SavingSource::Precedent => {
                "past tasks' unchanged files not read again, an estimate by their size"
            }
            SavingSource::Cache => "billed at the cached price, not the input price",
            SavingSource::Runaway => "one more call at the session's average input, an estimate",
        }
    }
}

/// One source's total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saving {
    pub source: SavingSource,
    pub tokens: u64,
    pub micro_usd: u64,
    pub count: u32,
}

impl Saving {
    fn is_zero(&self) -> bool {
        self.tokens == 0 && self.micro_usd == 0
    }

    /// `context strategist · 6 decisions · 23k · $0.07 (tokens not sent)`
    /// The cache's tokens were sent, only billed cheaper: `prompt cache ·
    /// 2 calls · 100k read · $0.18 (…)`, and they stay out of the total.
    pub fn line(&self) -> String {
        let read = if self.source == SavingSource::Cache {
            " read"
        } else {
            ""
        };
        format!(
            "{} · {} {} · {}{read} · ≈ {} ({})",
            self.source.label(),
            self.count,
            self.source.unit(self.count),
            crate::tokens_text(self.tokens),
            saved_usd(self.micro_usd),
            self.source.basis()
        )
    }
}

/// A saving in dollars: [`usd2`], but `< $0.01` for less than half a
/// cent that is not zero (never a `$0.00` that hides a saving).
pub fn saved_usd(micro_usd: u64) -> String {
    if micro_usd > 0 && micro_usd < FOOTER_MIN_MICRO_USD {
        "< $0.01".to_string()
    } else {
        usd2(micro_usd)
    }
}

/// Dollars with two decimals (`$0.12`), the way savings and budgets read.
pub fn usd2(micro_usd: u64) -> String {
    format!("${:.2}", micro_usd as f64 / 1_000_000.0)
}

/// The footer shows the saving only above half a cent.
pub const FOOTER_MIN_MICRO_USD: u64 = 5_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Totals {
    tokens: u64,
    micro_usd: u64,
    count: u32,
}

/// Savings over a session (or summed from the audit over a month), by
/// source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavingsLedger {
    sums: [Totals; 5],
    flushed: [Totals; 5],
    /// The session model's input price, dollars per million tokens (which
    /// is micro-dollars per token).
    input_per_mtok: f64,
}

impl SavingsLedger {
    /// Prices sources without their own dollars at `per_mtok` from here on
    /// (the session model's catalog input price).
    pub fn set_input_price(&mut self, per_mtok: f64) {
        self.input_per_mtok = if per_mtok.is_finite() && per_mtok > 0.0 {
            per_mtok
        } else {
            0.0
        };
    }

    /// `tokens` at the input price, in micro-dollars.
    pub fn price(&self, tokens: u64) -> u64 {
        (tokens as f64 * self.input_per_mtok).round() as u64
    }

    /// Counts one saving of `tokens`; `micro_usd` when the source knows
    /// its dollars, else the input price. A zero saving counts nothing.
    pub fn add(&mut self, source: SavingSource, tokens: u64, micro_usd: Option<u64>) {
        if tokens == 0 && micro_usd.unwrap_or(0) == 0 {
            return;
        }
        let usd = micro_usd.unwrap_or_else(|| self.price(tokens));
        self.add_line(source, tokens, usd, 1);
    }

    /// Adds a total read back (an audit row).
    pub fn add_line(&mut self, source: SavingSource, tokens: u64, micro_usd: u64, count: u32) {
        let s = &mut self.sums[source.index()];
        s.tokens = s.tokens.saturating_add(tokens);
        s.micro_usd = s.micro_usd.saturating_add(micro_usd);
        s.count = s.count.saturating_add(count);
    }

    fn saving(&self, i: usize, t: Totals) -> Saving {
        Saving {
            source: SavingSource::ALL[i],
            tokens: t.tokens,
            micro_usd: t.micro_usd,
            count: t.count,
        }
    }

    /// One source's total.
    pub fn get(&self, source: SavingSource) -> Saving {
        self.saving(source.index(), self.sums[source.index()])
    }

    /// The sources that saved anything, in [`SavingSource::ALL`] order.
    pub fn lines(&self) -> Vec<Saving> {
        (0..5)
            .map(|i| self.saving(i, self.sums[i]))
            .filter(|s| !s.is_zero())
            .collect()
    }

    /// Tokens not sent. The cache's reads were sent (billed cheaper), so
    /// they are not in it.
    pub fn tokens(&self) -> u64 {
        SavingSource::ALL
            .iter()
            .filter(|s| **s != SavingSource::Cache)
            .map(|s| self.sums[s.index()].tokens)
            .fold(0u64, u64::saturating_add)
    }

    pub fn micro_usd(&self) -> u64 {
        self.sums
            .iter()
            .map(|s| s.micro_usd)
            .fold(0u64, u64::saturating_add)
    }

    pub fn is_empty(&self) -> bool {
        self.lines().is_empty()
    }

    /// Everything counted so far is already in the audit (a ledger read
    /// back from it): the next [`SavingsLedger::take_unflushed`] writes
    /// only what comes after.
    pub fn mark_flushed(&mut self) {
        self.flushed = self.sums;
    }

    /// What was counted since the last call, per source (for the audit's
    /// `Saved` rows); nothing for a source that did not move.
    pub fn take_unflushed(&mut self) -> Vec<Saving> {
        let mut out = Vec::new();
        for i in 0..5 {
            let (now, then) = (self.sums[i], self.flushed[i]);
            let d = Totals {
                tokens: now.tokens.saturating_sub(then.tokens),
                micro_usd: now.micro_usd.saturating_sub(then.micro_usd),
                count: now.count.saturating_sub(then.count),
            };
            if d != Totals::default() {
                out.push(self.saving(i, d));
            }
            self.flushed[i] = now;
        }
        out
    }

    /// `saved this <scope> ≈ 41k tokens · $0.12`, or `None` when nothing
    /// was saved.
    pub fn head_line(&self, scope: &str) -> Option<String> {
        (!self.is_empty()).then(|| format!("saved this {scope} ≈ {}", self.amount(" tokens")))
    }

    /// `41k tokens · $0.12`, or `$0.12` alone when only the cache saved
    /// (its tokens were sent).
    pub fn amount(&self, unit: &str) -> String {
        match self.tokens() {
            0 => saved_usd(self.micro_usd()),
            t => format!(
                "{}{unit} · {}",
                crate::tokens_text(t),
                saved_usd(self.micro_usd())
            ),
        }
    }

    /// `/cost`'s block: the head line, then one line per source (zero
    /// sources left out); `nothing saved yet this session` when empty.
    pub fn cost_lines(&self) -> Vec<String> {
        match self.head_line("session") {
            None => vec![NOTHING_SAVED.to_string()],
            Some(head) => std::iter::once(head)
                .chain(self.lines().iter().map(|s| format!("  {}", s.line())))
                .collect(),
        }
    }

    /// What compaction saved net of its own cost, in micro-dollars: the
    /// tokens its folds, stubs and demotions removed, at the input price,
    /// less the summarizer calls. Counted once per removed token; the
    /// calls that did not resend them and the cache rebuild after a fold
    /// are not measured (see [`COMPACTION_BASIS`]).
    pub fn compaction_net(&self, summarizer_micro_usd: u64) -> u64 {
        self.get(SavingSource::Compaction)
            .micro_usd
            .saturating_sub(summarizer_micro_usd)
    }

    /// `/cost`'s savings block with caching and compaction apart: the head
    /// and the other sources as in [`SavingsLedger::cost_lines`], then
    /// `saved by prompt caching ≈ $x`, `saved by compaction ≈ $y` and
    /// `compaction cost $z`. The second item is the muted basis line.
    pub fn split_cost_lines(&self, summarizer_micro_usd: u64) -> (Vec<String>, &'static str) {
        let mut out: Vec<String> = Vec::new();
        match self.head_line("session") {
            None => out.push(NOTHING_SAVED.to_string()),
            Some(head) => {
                out.push(head);
                out.extend(
                    self.lines()
                        .iter()
                        .filter(|s| {
                            !matches!(s.source, SavingSource::Cache | SavingSource::Compaction)
                        })
                        .map(|s| format!("  {}", s.line())),
                );
            }
        }
        out.push(format!(
            "saved by prompt caching ≈ {}",
            saved_usd(self.get(SavingSource::Cache).micro_usd)
        ));
        out.push(format!(
            "saved by compaction ≈ {}",
            saved_usd(self.compaction_net(summarizer_micro_usd))
        ));
        out.push(format!(
            "compaction cost {} (the summarizer calls, in the spend above)",
            saved_usd(summarizer_micro_usd)
        ));
        (out, COMPACTION_BASIS)
    }

    /// The governance column's line: `saved ≈ 41k · $0.12`.
    pub fn column_line(&self) -> Option<String> {
        (!self.is_empty()).then(|| format!("saved ≈ {}", self.amount("")))
    }

    /// The row under the input: `saved ≈ $0.12`, only above half a cent.
    pub fn footer_text(&self) -> Option<String> {
        (self.micro_usd() > FOOTER_MIN_MICRO_USD)
            .then(|| format!("saved ≈ {}", usd2(self.micro_usd())))
    }

    /// Sums the `Saved` rows of `events` (one task, or many).
    pub fn from_events<'a>(events: impl IntoIterator<Item = &'a Event>) -> SavingsLedger {
        let mut l = SavingsLedger::default();
        for e in events {
            l.add_event(&e.kind);
        }
        l
    }

    /// Adds one `Saved` row; any other event is ignored.
    pub fn add_event(&mut self, kind: &EventKind) {
        if let EventKind::Saved {
            source,
            tokens,
            usd,
            count,
        } = kind
            && let Some(s) = SavingSource::from_key(source)
        {
            let micro = if usd.is_finite() && *usd > 0.0 {
                (usd * 1_000_000.0).round() as u64
            } else {
                0
            };
            self.add_line(s, *tokens, micro, (*count).max(1));
        }
    }

    /// The per-source table `govrun summary --month` prints under its
    /// head line.
    pub fn table_lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "{:<20} {:>7} {:>9} {:>9}",
            "source", "count", "tokens", "dollars"
        )];
        for s in self.lines() {
            out.push(format!(
                "{:<20} {:>7} {:>9} {:>9}",
                s.source.label(),
                s.count,
                crate::tokens_text(s.tokens),
                format!("≈ {}", saved_usd(s.micro_usd))
            ));
        }
        out
    }
}

/// A session's ledger, shared between the agent and its hooks.
pub type SharedSavings = std::sync::Arc<std::sync::Mutex<SavingsLedger>>;

/// The muted line under the savings in `/cost` and the receipt.
pub const SAVINGS_ESTIMATE_LINE: &str = "savings are estimates: what the same tokens would have cost at the full input price, minus what was paid; your bill shows only what was charged.";

/// `/cost` when nothing was saved.
/// What the compaction figure counts and what it leaves out.
pub const COMPACTION_BASIS: &str = "compaction: tokens removed once, at the input price, less the summarizer's cost; resends avoided on later calls and the cache rebuild after a fold are not counted";

pub const NOTHING_SAVED: &str = "nothing saved yet this session";

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger() -> SavingsLedger {
        let mut l = SavingsLedger::default();
        // $3 per million input tokens: 3 micro-dollars a token.
        l.set_input_price(3.0);
        l
    }

    #[test]
    fn totals_saturate_instead_of_overflowing() {
        let mut l = SavingsLedger::default();
        l.add_line(SavingSource::Strategist, u64::MAX, u64::MAX, 1);
        l.add_line(SavingSource::Runaway, u64::MAX, u64::MAX, 1);
        assert_eq!(l.tokens(), u64::MAX);
        assert_eq!(l.micro_usd(), u64::MAX);
    }

    #[test]
    fn sources_add_up_at_the_input_price_unless_they_bring_dollars() {
        let mut l = ledger();
        assert_eq!(l.cost_lines(), vec!["nothing saved yet this session"]);
        assert_eq!(l.column_line(), None);
        assert_eq!(l.footer_text(), None);
        for _ in 0..6 {
            l.add(SavingSource::Strategist, 4_000, None);
        }
        l.add(SavingSource::Cache, 18_000, Some(48_600));
        // Zero savings count nothing.
        l.add(SavingSource::Runaway, 0, None);
        assert_eq!(l.get(SavingSource::Strategist).micro_usd, 72_000);
        // The cache's reads were sent: not in the token total.
        assert_eq!(l.tokens(), 24_000);
        assert_eq!(
            l.cost_lines(),
            vec![
                "saved this session ≈ 24k tokens · $0.12".to_string(),
                "  context strategist · 6 decisions · 24k · ≈ $0.07 (tokens not sent)".to_string(),
                "  prompt cache · 1 call · 18k read · ≈ $0.05 (billed at the cached price, not the input price)"
                    .to_string(),
            ]
        );
        assert_eq!(l.column_line().as_deref(), Some("saved ≈ 24k · $0.12"));
        assert_eq!(l.footer_text().as_deref(), Some("saved ≈ $0.12"));
    }

    #[test]
    fn the_footer_waits_for_half_a_cent() {
        let mut l = ledger();
        l.add(SavingSource::Compaction, 1_000, None);
        assert_eq!(l.micro_usd(), 3_000);
        assert_eq!(l.footer_text(), None);
        // Under half a cent: never a `$0.00` that hides it.
        assert_eq!(l.column_line().as_deref(), Some("saved ≈ 1k · < $0.01"));
        assert!(
            l.cost_lines()[1].contains(" · ≈ < $0.01 ("),
            "{:?}",
            l.cost_lines()
        );
        l.add(SavingSource::Compaction, 1_000, None);
        assert_eq!(l.footer_text().as_deref(), Some("saved ≈ $0.01"));
    }

    #[test]
    fn unflushed_rows_are_the_deltas_and_read_back_the_same() {
        let mut l = ledger();
        l.add(SavingSource::Precedent, 14_000, None);
        l.add(SavingSource::Runaway, 8_000, None);
        let first = l.take_unflushed();
        assert_eq!(first.len(), 2);
        assert!(l.take_unflushed().is_empty());
        l.add(SavingSource::Precedent, 1_000, None);
        let second = l.take_unflushed();
        assert_eq!(
            second,
            vec![Saving {
                source: SavingSource::Precedent,
                tokens: 1_000,
                micro_usd: 3_000,
                count: 1
            }]
        );
        // The audit rows sum back to the ledger.
        let events: Vec<Event> = first
            .iter()
            .chain(second.iter())
            .map(|s| Event {
                prev: None,
                id: uuid::Uuid::new_v4(),
                task_id: uuid::Uuid::nil(),
                at: chrono::Utc::now(),
                kind: EventKind::Saved {
                    source: s.source.key().to_string(),
                    tokens: s.tokens,
                    usd: s.micro_usd as f64 / 1_000_000.0,
                    count: s.count,
                },
            })
            .collect();
        let back = SavingsLedger::from_events(&events);
        assert_eq!(back.lines(), l.lines());
        assert_eq!(back.table_lines().len(), 3);
        assert!(back.table_lines()[1].starts_with("precedent"));
    }
}
