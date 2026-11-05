//! Work a session does outside a turn (`/learn deep`, for one): the pieces
//! such a caller needs from the agent, and the path its audit events take
//! to the gate's audit sink, the same sink every turn writes to.

use std::path::Path;
use std::sync::Arc;

use govrun_core::EventKind;
use govrun_provider::{Cost, Provider, Usage};

use crate::Agent;

impl Agent {
    /// The provider this agent calls, for a one-off call outside a turn.
    pub fn provider(&self) -> Arc<dyn Provider> {
        self.provider.clone()
    }

    /// The workspace this agent works in.
    pub fn workspace(&self) -> &Path {
        &self.cfg.workspace
    }

    /// Sends `events` produced outside a turn through the gate to its
    /// audit sink, in order, off the runtime thread. `ModelCall`,
    /// `GuideApplied` and `SensorRan` rows are recorded; the gate decides
    /// every other kind itself, so those are not accepted from outside and
    /// are skipped. Returns how many rows were recorded. A failed audit
    /// write marks the gate's audit degraded, as for any other row.
    pub async fn record_events(&self, events: Vec<EventKind>) -> usize {
        let gate = self.gate.clone();
        tokio::task::spawn_blocking(move || {
            let mut n = 0;
            for e in events {
                match e {
                    EventKind::ModelCall {
                        provider,
                        model,
                        input_tokens,
                        output_tokens,
                        cost_usd,
                        latency_ms,
                        context_files,
                        route,
                        cache_read_tokens,
                        cache_write_tokens,
                    } => {
                        // `input_tokens` counts the cache reads and writes;
                        // the gate adds them back.
                        let cache_read = u32::try_from(cache_read_tokens).unwrap_or(u32::MAX);
                        let cache_write = u32::try_from(cache_write_tokens).unwrap_or(u32::MAX);
                        let uncached = input_tokens
                            .saturating_sub(u64::from(cache_read))
                            .saturating_sub(u64::from(cache_write));
                        let usage = Usage {
                            input: u32::try_from(uncached).unwrap_or(u32::MAX),
                            output: u32::try_from(output_tokens).unwrap_or(u32::MAX),
                            cache_read,
                            cache_write,
                        };
                        let micros = (cost_usd * 1_000_000.0).round();
                        let cost = Cost {
                            input: if micros.is_finite() && micros > 0.0 {
                                micros as u64
                            } else {
                                0
                            },
                            ..Cost::default()
                        };
                        gate.model_call(
                            &provider,
                            &model,
                            usage,
                            cost,
                            latency_ms,
                            context_files,
                            route,
                        );
                    }
                    EventKind::GuideApplied { source, tokens } => {
                        gate.guide_applied(&source, tokens);
                    }
                    EventKind::SensorRan {
                        tool,
                        findings,
                        corrected,
                        summary,
                    } => gate.sensor_ran(&tool, findings, corrected, &summary),
                    _ => continue,
                }
                n += 1;
            }
            n
        })
        .await
        .unwrap_or(0)
    }
}
