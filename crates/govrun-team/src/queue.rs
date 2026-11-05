//! The work queue of a swarm: items are pulled by whichever worker starts
//! next, never assigned up front, so a slow worker holds nobody up.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Items waiting for a worker. Cheap to clone; clones share the queue.
#[derive(Debug, Clone, Default)]
pub struct Queue {
    items: Arc<Mutex<VecDeque<String>>>,
}

impl Queue {
    pub fn new(items: impl IntoIterator<Item = String>) -> Self {
        Self {
            items: Arc::new(Mutex::new(items.into_iter().collect())),
        }
    }

    /// The next item, if any is left.
    pub fn pull(&self) -> Option<String> {
        self.items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    /// Items not yet pulled.
    pub fn len(&self) -> usize {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_come_out_in_order_once() {
        let q = Queue::new(["a".to_string(), "b".to_string()]);
        let other = q.clone();
        assert_eq!(q.pull().as_deref(), Some("a"));
        assert_eq!(other.pull().as_deref(), Some("b"));
        assert!(q.pull().is_none() && q.is_empty());
    }
}
