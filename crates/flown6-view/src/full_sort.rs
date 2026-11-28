//! Full order of a sort without an index (a field from `data`, the content) computed in the
//! background (ADR 0013 addendum 2026-11-17).
//!
//! Page 1 of such a sort reads only the first rows; the first deeper page needs the whole order
//! (seconds with millions of records), which is then kept in [`crate::cache::IdLists`]. While the
//! user looks at page 1, one background pass computes that order, so the deeper page finds it.
//!
//! Bounded: one pass at a time per case (a pass for another sort cancels the running one), it
//! stops when the case revision changes or the case is closed, pauses while requests run
//! ([`crate::activity`]) and only starts if the order fits into the cache budget. A deep page
//! that arrives while the pass for its own order runs waits for it (and lifts the pauses) instead
//! of computing the same order a second time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A running pass.
#[derive(Clone)]
pub struct Job {
    pub key: String,
    cancel: Arc<AtomicBool>,
    urgent: Arc<AtomicBool>,
}

impl Job {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Somebody waits for the result: no pauses any more.
    pub fn urgent(&self) -> bool {
        self.urgent.load(Ordering::Relaxed)
    }

    fn same(&self, other: &Job) -> bool {
        Arc::ptr_eq(&self.cancel, &other.cancel)
    }
}

/// The slot of the case's background pass.
#[derive(Default)]
pub struct FullSorts {
    running: Mutex<Option<Job>>,
    done: Condvar,
}

impl FullSorts {
    /// Claims the slot for `key`. `None` if the pass for `key` is already running; a pass for
    /// another key is cancelled (superseded).
    pub fn claim(&self, key: &str) -> Option<Job> {
        let mut g = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = g.as_ref() {
            if j.key == key && !j.cancelled() {
                return None;
            }
            j.cancel.store(true, Ordering::Relaxed);
        }
        let job = Job {
            key: key.to_string(),
            cancel: Arc::new(AtomicBool::new(false)),
            urgent: Arc::new(AtomicBool::new(false)),
        };
        *g = Some(job.clone());
        Some(job)
    }

    /// The pass `job` ended (finished, failed or cancelled).
    pub fn finish(&self, job: &Job) {
        let mut g = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|j| j.same(job)) {
            *g = None;
        }
        drop(g);
        self.done.notify_all();
    }

    /// Cancels the running pass, if any.
    pub fn cancel(&self) {
        let mut g = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = g.take() {
            j.cancel.store(true, Ordering::Relaxed);
        }
        drop(g);
        self.done.notify_all();
    }

    /// If the pass for `key` is running: marks it urgent and waits until it ends, at most `max`
    /// or until `gave_up` returns true. Returns whether there was such a pass.
    pub fn wait(&self, key: &str, max: Duration, gave_up: &dyn Fn() -> bool) -> bool {
        let until = Instant::now() + max;
        let mut g = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = g
            .as_ref()
            .filter(|j| j.key == key && !j.cancelled())
            .cloned()
        else {
            return false;
        };
        job.urgent.store(true, Ordering::Relaxed);
        while g.as_ref().is_some_and(|j| j.same(&job)) && !gave_up() {
            let now = Instant::now();
            if now >= until {
                break;
            }
            let step = (until - now).min(Duration::from_millis(200));
            g = self
                .done
                .wait_timeout(g, step)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn one_pass_at_a_time_and_another_key_supersedes() {
        let s = FullSorts::default();
        let a = s.claim("a").unwrap();
        assert!(s.claim("a").is_none());
        let b = s.claim("b").unwrap();
        assert!(a.cancelled());
        assert!(!b.cancelled());
        // The superseded pass ending does not free the slot of the new one.
        s.finish(&a);
        assert!(s.claim("b").is_none());
        s.finish(&b);
        assert!(s.claim("b").is_some());
        s.cancel();
        assert!(s.claim("b").is_some());
    }

    #[test]
    fn wait_marks_urgent_and_returns_when_the_pass_ends() {
        let s = Arc::new(FullSorts::default());
        let job = s.claim("k").unwrap();
        assert!(!s.wait("other", Duration::from_secs(1), &|| false));
        let s2 = s.clone();
        let j2 = job.clone();
        let t = std::thread::spawn(move || {
            while !j2.urgent() {
                std::thread::sleep(Duration::from_millis(5));
            }
            s2.finish(&j2);
        });
        let started = Instant::now();
        assert!(s.wait("k", Duration::from_secs(10), &|| false));
        assert!(started.elapsed() < Duration::from_secs(5));
        t.join().unwrap();
    }
}
