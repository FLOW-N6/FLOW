//! Is the user waiting for something? Background work that reads a lot (warm-ups, seek anchors,
//! similarity index) waits until the API has been quiet for a moment: on a slow drive (USB) it
//! would otherwise compete with the first requests after opening a large case.
//!
//! Short requests (status polls, below [`SHORT`]) do not count as activity.

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Requests shorter than this do not delay background work.
const SHORT: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Activity {
    /// Running requests: number → start.
    running: Mutex<HashMap<u64, Instant>>,
    next: AtomicU64,
    /// End of the last request that took at least [`SHORT`], in ms since [`epoch`].
    busy_until: AtomicU64,
}

fn epoch() -> Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    *E.get_or_init(Instant::now)
}

fn activity() -> &'static Activity {
    static A: OnceLock<Activity> = OnceLock::new();
    A.get_or_init(Activity::default)
}

fn ms(t: Instant) -> u64 {
    t.saturating_duration_since(epoch()).as_millis() as u64
}

/// Removes the request from the running ones, also when it is cancelled.
struct Running {
    id: u64,
    start: Instant,
}

impl Drop for Running {
    fn drop(&mut self) {
        let a = activity();
        a.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
        if self.start.elapsed() >= SHORT {
            a.busy_until
                .fetch_max(ms(Instant::now()), Ordering::Relaxed);
        }
    }
}

/// Middleware: notes the start and end of every request.
pub async fn track(req: Request, next: Next) -> Response {
    let a = activity();
    let id = a.next.fetch_add(1, Ordering::Relaxed);
    let start = Instant::now();
    a.running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, start);
    let _running = Running { id, start };
    next.run(req).await
}

/// No request running for longer than [`SHORT`], and none that took longer ended within `d`.
pub fn quiet_for(d: Duration) -> bool {
    let a = activity();
    let now = Instant::now();
    let busy = a
        .running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .any(|s| now.saturating_duration_since(*s) >= SHORT);
    !busy && ms(now).saturating_sub(a.busy_until.load(Ordering::Relaxed)) >= d.as_millis() as u64
}

/// Waits until [`quiet_for`] `d` holds or `stop` returns true.
pub fn wait_quiet(d: Duration, stop: &dyn Fn() -> bool) {
    while !stop() && !quiet_for(d) {
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_requests_delay_short_ones_do_not() {
        let _ = epoch();
        std::thread::sleep(Duration::from_millis(20));
        let a = activity();
        // A long request that just ended.
        a.busy_until
            .fetch_max(ms(Instant::now()), Ordering::Relaxed);
        assert!(!quiet_for(Duration::from_secs(5)));
        assert!(quiet_for(Duration::ZERO));
    }
}
