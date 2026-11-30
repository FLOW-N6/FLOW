//! In-memory ring buffer of the last events (ADR 0090 §3), source of the diagnostic report.

use crate::{Class, Event, Sink, to_json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

/// Number of events kept.
pub const CAPACITY: usize = 1000;

/// Ring buffer sink; [`Ring::global`] is the one [`crate::init`] registers.
#[derive(Clone)]
pub struct Ring {
    inner: Arc<Mutex<VecDeque<serde_json::Value>>>,
}

impl Ring {
    pub fn new() -> Self {
        Ring {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
        }
    }

    /// The ring buffer of the process.
    pub fn global() -> Ring {
        static G: OnceLock<Ring> = OnceLock::new();
        G.get_or_init(Ring::new).clone()
    }

    pub fn snapshot(&self) -> Vec<serde_json::Value> {
        self.inner
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }
}

impl Default for Ring {
    fn default() -> Self {
        Self::new()
    }
}

impl Sink for Ring {
    fn max_class(&self) -> Class {
        Class::Technical
    }

    fn write(&self, ev: &Event<'_>) {
        if let Ok(mut q) = self.inner.lock() {
            if q.len() == CAPACITY {
                q.pop_front();
            }
            q.push_back(to_json(ev));
        }
    }
}

/// The last events of this process, oldest first (technical class at most).
pub fn ring_snapshot() -> Vec<serde_json::Value> {
    Ring::global().snapshot()
}
