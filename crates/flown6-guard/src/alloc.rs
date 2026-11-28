//! Memory budget per activity: an allocator that counts per thread what an activity allocates
//! net.
//!
//! Broken length fields lead to huge allocations; if one fails, Rust terminates the
//! process (this cannot be caught). Hence: if an activity exceeds its budget, it is
//! aborted softly ([`crate::check`] reports it). Under a supervisor there is also a hard
//! limit (a request larger than the budget, or net more than twice the budget): the
//! activity goes into the journal with a reason and the request fails, the process exits, the
//! supervisor restarts and skips the activity. Without a hard limit the whole machine would
//! otherwise be pushed into swap.
//!
//! Only the thread running the activity is counted; frees in other threads
//! (e.g. records taken over by the writer) do not count against it. That is enough to
//! detect runaway parsers; it is not an exact memory balance.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs::File;
use std::io::Write;
use std::sync::OnceLock;

/// Length of the remembered key (for the journal line without allocation). Longer keys appear
/// truncated in the `M` line; the analysis maps them back via the open activity.
pub(crate) const KEY_MAX: usize = 200;

thread_local! {
    static NET: Cell<i64> = const { Cell::new(0) };
    static LIMIT: Cell<i64> = const { Cell::new(0) };
    static TRIPPED: Cell<bool> = const { Cell::new(false) };
    static KEY: Cell<[u8; KEY_MAX]> = const { Cell::new([0; KEY_MAX]) };
    static KEY_LEN: Cell<usize> = const { Cell::new(0) };
}

static JOURNAL: OnceLock<File> = OnceLock::new();

pub(crate) fn set_journal(f: File) {
    let _ = JOURNAL.set(f);
}

/// State of the outer activity, which [`end`] restores.
#[derive(Clone, Copy)]
pub(crate) struct Saved {
    net: i64,
    limit: i64,
    tripped: bool,
    key: [u8; KEY_MAX],
    key_len: usize,
}

pub(crate) fn begin(key: &str, budget: u64) -> Saved {
    let saved = Saved {
        net: NET.with(Cell::get),
        limit: LIMIT.with(Cell::get),
        tripped: TRIPPED.with(Cell::get),
        key: KEY.with(Cell::get),
        key_len: KEY_LEN.with(Cell::get),
    };
    let mut k = [0u8; KEY_MAX];
    // Truncate at a character boundary: half a UTF-8 sequence would make the journal unreadable.
    let mut n = key.len().min(KEY_MAX);
    while n > 0 && !key.is_char_boundary(n) {
        n -= 1;
    }
    k[..n].copy_from_slice(&key.as_bytes()[..n]);
    KEY.with(|c| c.set(k));
    KEY_LEN.with(|c| c.set(n));
    NET.with(|c| c.set(0));
    LIMIT.with(|c| c.set(i64::try_from(budget).unwrap_or(i64::MAX)));
    TRIPPED.with(|c| c.set(false));
    saved
}

pub(crate) fn end(s: Saved) {
    let inner = NET.with(Cell::get);
    NET.with(|c| c.set(s.net.saturating_add(inner)));
    LIMIT.with(|c| c.set(s.limit));
    TRIPPED.with(|c| c.set(s.tripped));
    KEY.with(|c| c.set(s.key));
    KEY_LEN.with(|c| c.set(s.key_len));
}

pub(crate) fn tripped() -> bool {
    TRIPPED.try_with(Cell::get).unwrap_or(false)
}

/// Net allocated memory of the current activity of this thread.
pub fn current_net() -> i64 {
    NET.try_with(Cell::get).unwrap_or(0)
}

/// Books `delta` bytes. `false`: hard limit, the request should fail.
#[inline]
fn account(delta: i64) -> bool {
    let Ok(limit) = LIMIT.try_with(Cell::get) else {
        return true;
    };
    let Ok(net) = NET.try_with(|c| {
        let v = c.get().saturating_add(delta);
        c.set(v);
        v
    }) else {
        return true;
    };
    if limit <= 0 || delta <= 0 || net <= limit {
        return true;
    }
    let _ = TRIPPED.try_with(|c| c.set(true));
    let hard = delta > limit || net > limit.saturating_mul(2);
    if hard && let Some(j) = JOURNAL.get() {
        // Without allocation: assemble the line on the stack.
        let mut line = [0u8; KEY_MAX + 4];
        line[0] = b'M';
        line[1] = b' ';
        let key = KEY.try_with(Cell::get).unwrap_or([0; KEY_MAX]);
        let n = KEY_LEN.try_with(Cell::get).unwrap_or(0).min(KEY_MAX);
        line[2..2 + n].copy_from_slice(&key[..n]);
        line[2 + n] = b'\n';
        let mut f: &File = j;
        let _ = f.write_all(&line[..3 + n]);
        // Book back: the request does not happen.
        let _ = NET.try_with(|c| c.set(c.get().saturating_sub(delta)));
        return false;
    }
    true
}

#[inline]
fn size(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Allocator with a budget per activity; install in the program with `#[global_allocator]`.
pub struct GuardAlloc;

// SAFETY: passes everything on to `System`; the bookkeeping itself allocates no memory.
unsafe impl GlobalAlloc for GuardAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !account(size(layout.size())) {
            return std::ptr::null_mut();
        }
        // SAFETY: same preconditions as the call.
        unsafe { System.alloc(layout) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !account(size(layout.size())) {
            return std::ptr::null_mut();
        }
        // SAFETY: same preconditions as the call.
        unsafe { System.alloc_zeroed(layout) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        account(-size(layout.size()));
        // SAFETY: same preconditions as the call.
        unsafe { System.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let delta = size(new_size).saturating_sub(size(layout.size()));
        if !account(delta) {
            return std::ptr::null_mut();
        }
        // SAFETY: same preconditions as the call.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            account(-delta);
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_limit_trips_without_global_allocator() {
        // In the test program GuardAlloc is not global: check the booking directly.
        let s = begin("test:speicher", 1000);
        assert!(account(600));
        assert!(!tripped());
        assert!(account(600));
        assert!(tripped());
        end(s);
        assert!(!tripped());
    }
}
