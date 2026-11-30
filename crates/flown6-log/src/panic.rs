//! Panics (ADR 0090 §6.3): recorded with source location and code only, never with their message
//! (it may contain paths or values of the evidence).

use crate::code::{Level, codes};
use crate::{SourceLoc, tech};
use std::cell::Cell;
use std::panic::PanicHookInfo;

thread_local! {
    /// (address of the hook info, ms) of the panic recorded last on this thread: several chained
    /// hooks (guard, CLI, this one) record one panic once.
    static LAST: Cell<(usize, i64)> = const { Cell::new((0, 0)) };
}

/// Records a panic as `log.panic` with its normalised location. Idempotent for chained hooks.
pub fn record_panic(info: &PanicHookInfo<'_>) {
    let addr = std::ptr::from_ref(info) as usize;
    let now = crate::now_ms();
    let dup = LAST.with(|l| {
        let (a, t) = l.get();
        l.set((addr, now));
        a == addr && (now - t).abs() < 1000
    });
    if dup {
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
