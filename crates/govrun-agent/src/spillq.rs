//! Spill writes queued in memory and flushed off the async runtime's
//! thread. The ledger calls `put` synchronously; this store answers with
//! the content-addressed handle at once and keeps the write for later.
//! The handle is the one every store in `govrun-context` gives (the
//! content key and the byte length).

use std::ops::Range;
use std::sync::{Arc, Mutex};

use govrun_context::spill::spill_key;
use govrun_context::{SpillHandle, SpillStore};

/// A write-behind front for a spill store.
#[derive(Default)]
pub struct Queued {
    pending: Mutex<Vec<(String, String)>>,
}

impl Queued {
    /// Writes everything queued to `inner` on a blocking thread and reads
    /// each one back. Returns the keys that did not land (the store handed
    /// back another handle, or cannot return the content).
    pub async fn flush(&self, inner: Arc<dyn SpillStore + Send + Sync>) -> Vec<String> {
        let batch = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        if batch.is_empty() {
            return Vec::new();
        }
        let keys: Vec<String> = batch.iter().map(|(_, c)| spill_key(c)).collect();
        tokio::task::spawn_blocking(move || {
            let mut failed = Vec::new();
            for (call_id, content) in batch {
                let want = SpillHandle {
                    key: spill_key(&content),
                    bytes: content.len() as u64,
                };
                let got = inner.put(&call_id, &content);
                let readable = content.is_empty() || inner.get(&got, Some(0..1)).is_some();
                if got != want || !readable {
                    failed.push(want.key);
                }
            }
            failed
        })
        .await
        .unwrap_or(keys)
    }
}

impl SpillStore for Queued {
    fn put(&self, call_id: &str, content: &str) -> SpillHandle {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((call_id.to_string(), content.to_string()));
        SpillHandle {
            key: spill_key(content),
            bytes: content.len() as u64,
        }
    }

    /// Queued content is not readable until flushed.
    fn get(&self, _h: &SpillHandle, _range: Option<Range<usize>>) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use govrun_context::MemSpill;

    #[tokio::test]
    async fn handles_match_the_inner_store_and_flush_writes() {
        let inner = Arc::new(MemSpill::default());
        let q = Queued::default();
        let h = q.put("c1", "some output");
        assert_eq!(inner.len(), 0);
        assert!(q.flush(inner.clone()).await.is_empty());
        assert_eq!(inner.len(), 1);
        assert_eq!(inner.get(&h, None).as_deref(), Some("some output"));
        assert_eq!(h, inner.put("c1", "some output"));
    }

    /// Accepts writes and keeps nothing.
    struct Lost;
    impl SpillStore for Lost {
        fn put(&self, _call_id: &str, content: &str) -> SpillHandle {
            SpillHandle {
                key: spill_key(content),
                bytes: content.len() as u64,
            }
        }
        fn get(&self, _h: &SpillHandle, _r: Option<Range<usize>>) -> Option<String> {
            None
        }
    }

    #[tokio::test]
    async fn a_write_that_did_not_land_is_reported() {
        let q = Queued::default();
        let h = q.put("c1", "output");
        assert_eq!(q.flush(Arc::new(Lost)).await, vec![h.key]);
    }
}
