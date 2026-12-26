//! Panics (ADR 0090 §6.3): recorded with source location and code only, never with their message
//! (it may contain paths or values of the evidence).

use crate::code::{Level, codes};
use crate::{SourceLoc, tech};
use std::cell::Cell;
use std::panic::PanicHookInfo;

thread_local! {
    /// The panic recorded last on this thread: several chained hooks (guard, CLI, this one)
    /// record one panic once.
    static LAST: Cell<Option<Seen>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct Seen {
    /// Address of the hook info: the same for all hooks of one panic, but often also for the next
    /// panic (same stack depth), therefore also the location.
    addr: usize,
    /// Address of the file name, line and column.
    place: (usize, u32, u32),
    ms: i64,
}

/// Is this the first hook of a panic?
fn first(seen: Seen) -> bool {
    let last = LAST.with(|l| l.replace(Some(seen)));
    !last.is_some_and(|l| {
        l.addr == seen.addr && l.place == seen.place && (seen.ms - l.ms).abs() < 1000
    })
}

/// The last panic of this thread has been caught: another one is recorded even if it comes from
/// the same place right after it.
pub fn panic_caught() {
    LAST.with(|l| l.set(None));
}

/// Records a panic as `log.panic` with its normalised location. Idempotent for chained hooks.
pub fn record_panic(info: &PanicHookInfo<'_>) {
    let seen = Seen {
        addr: std::ptr::from_ref(info) as usize,
        place: info.location().map_or((0, 0, 0), |l| {
            (l.file().as_ptr() as usize, l.line(), l.column())
        }),
        ms: crate::now_ms(),
    };
    if !first(seen) {
        return;
    }
    let loc = info
        .location()
        .map(|l| SourceLoc::new(l.file(), l.line()))
        .unwrap_or_else(|| SourceLoc::new("unknown", 0));
    crate::event!(Level::Error, codes::PANIC, location = tech(loc));
}

/// The location of a panic as text (`crates/…/x.rs:12`), for messages to the user.
pub fn panic_location(info: &PanicHookInfo<'_>) -> String {
    info.location()
        .map(|l| SourceLoc::new(l.file(), l.line()).to_string())
        .unwrap_or_else(|| "unknown".into())
}

/// Installs a hook that records every panic. Debug builds also call the previous hook (message on
/// stderr for developers); release builds print nothing.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_panic(info);
        if cfg!(debug_assertions) {
            prev(info);
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One panic seen by several hooks counts once; another place, or the same place after the
    /// first one was caught, is another panic although the stack address is the same.
    #[test]
    fn separate_panics_in_quick_succession_are_all_recorded() {
        let at = |line: u32, ms: i64| Seen {
            addr: 1,
            place: (2, line, 1),
            ms,
        };
        panic_caught();
        assert!(first(at(10, 1_000)));
        assert!(!first(at(10, 1_001)), "second hook of the same panic");
        assert!(first(at(20, 1_002)), "another place");
        panic_caught();
        assert!(first(at(20, 1_003)), "caught in between");
        assert!(first(at(20, 5_000)), "much later");
    }
}
