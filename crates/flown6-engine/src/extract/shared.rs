//! Shared preliminary work per source file: what depends only on the file and not on the description
//! file (events of an `.evtx`, a registry hive with replayed logs, the rows of an
//! ESE table, the tree of a plist) is produced once and serves all descriptions of the same
//! file – just as [`super::sqlite::SqliteCopies`] shares the copy of a database.
//!
//! Jobs run in the order description × file on arbitrary workers: two jobs
//! for the same file can run simultaneously or far apart. Therefore:
//!
//! - A path is registered only if at least two jobs read it; all others work
//!   as without the cache (stream instead of collection, no additional memory).
//! - Whoever comes first reads; a second job waits for it instead of reading the same thing
//!   again. The lock applies only while reading, never while rows are passed on (there
//!   a job can wait for the writer, and the writer for the waiting one).
//! - Everything together occupies at most `limit` bytes (estimated). If something does not fit, it is not
//!   held and the jobs read for themselves, as before.
//! - With the last job of a file ([`ParseCache::release`]) its content is released.
//!
//! Whether a job is served from the cache or reads for itself does not change its rows.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

type Stored = Arc<dyn Any + Send + Sync>;

pub struct ParseCache {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    limit: u64,
    used: AtomicU64,
}

struct Slot {
    /// Open jobs for this path.
    users: AtomicUsize,
    /// One slot per form (type) and part (e.g. table name).
    cells: Mutex<HashMap<(TypeId, String), Arc<Cell>>>,
    /// Held bytes of all slots.
    bytes: AtomicU64,
}

struct Cell {
    state: Mutex<State>,
}

enum State {
    Empty,
    /// Not held (too large): every job reads for itself.
    Declined,
    Ready(Stored),
}

/// Result of reading for [`ParseCache::get`].
pub enum Parsed<T> {
    /// Complete and within budget: hold for all jobs of the file.
    Share(T),
    /// Only for this job (e.g. incomplete because its budget is exceeded).
    Private(T),
    /// Do not hold; this and all further jobs read for themselves.
    Decline,
    /// Do not hold (no room), but what was read still serves this job; all further ones read
    /// for themselves – and without waiting for each other.
    DeclineWith(T),
}

/// Room in memory that a reader occupies step by step.
pub struct Room<'c> {
    cache: &'c ParseCache,
    taken: std::cell::Cell<u64>,
}

impl Room<'_> {
    /// Occupies `bytes`; `false` if the budget is not sufficient (then stop collecting).
    pub fn grow(&self, bytes: u64) -> bool {
        let before = self.cache.used.fetch_add(bytes, Ordering::AcqRel);
        if before.saturating_add(bytes) > self.cache.limit {
            self.cache.used.fetch_sub(bytes, Ordering::AcqRel);
            return false;
        }
        self.taken.set(self.taken.get() + bytes);
        true
    }

    /// Returns `bytes` (e.g. the file itself if only what was read remains).
    pub fn shrink(&self, bytes: u64) {
        let bytes = bytes.min(self.taken.get());
        self.taken.set(self.taken.get() - bytes);
        self.cache.used.fetch_sub(bytes, Ordering::AcqRel);
    }
}

impl Drop for Room<'_> {
    fn drop(&mut self) {
        self.cache
            .used
            .fetch_sub(self.taken.get(), Ordering::AcqRel);
    }
}

impl ParseCache {
    /// `paths`: the path of every job that can use the cache (one entry per job).
    pub fn new<'p>(paths: impl IntoIterator<Item = &'p str>, limit: u64) -> ParseCache {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for p in paths {
            *counts.entry(p).or_default() += 1;
        }
        let slots = counts
            .into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(p, n)| {
                (
                    p.to_string(),
                    Arc::new(Slot {
                        users: AtomicUsize::new(n),
                        cells: Mutex::new(HashMap::new()),
                        bytes: AtomicU64::new(0),
                    }),
                )
            })
            .collect();
        ParseCache {
            slots: Mutex::new(slots),
            limit,
            used: AtomicU64::new(0),
        }
    }

    /// Default for `limit`: one eighth of free memory, 64 MiB to 1 GiB.
    pub fn default_limit() -> u64 {
        crate::resources::memory()
            .map_or(256 << 20, |(_, avail)| (avail / 8).clamp(64 << 20, 1 << 30))
    }

    /// A job for `path` is finished; the last one releases the content.
    pub fn release(&self, path: &str) {
        let Ok(mut slots) = self.slots.lock() else {
            return;
        };
        if slots
            .get(path)
            .is_some_and(|s| s.users.fetch_sub(1, Ordering::AcqRel) <= 1)
            && let Some(s) = slots.remove(path)
        {
            self.used
                .fetch_sub(s.bytes.load(Ordering::Acquire), Ordering::AcqRel);
        }
    }

    /// Estimated held bytes.
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }

    /// The shared form `T` of `path` (part `part`, otherwise empty). If it is missing, `parse` reads – with
    /// a [`Room`] through which it occupies its room. `None`: nothing shared (path not
    /// registered or too large), the caller reads as without the cache. Errors are not
    /// held: every job reports its own.
    pub fn get<T, E>(
        &self,
        path: &str,
        part: &str,
        parse: impl FnOnce(&Room<'_>) -> Result<Parsed<T>, E>,
    ) -> Result<Option<Arc<T>>, E>
    where
        T: Any + Send + Sync,
    {
        let Some(slot) = self
            .slots
            .lock()
            .ok()
            .and_then(|slots| slots.get(path).cloned())
        else {
            return Ok(None);
        };
        let cell = slot
            .cells
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((TypeId::of::<T>(), part.to_string()))
            .or_insert_with(|| {
                Arc::new(Cell {
                    state: Mutex::new(State::Empty),
                })
            })
            .clone();
        // A crash (panic) in the reader leaves the slot empty: the next one reads for itself.
        let mut state = cell.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            State::Ready(v) => return Ok(v.clone().downcast::<T>().ok()),
            State::Declined => return Ok(None),
            State::Empty => {}
        }
        let room = Room {
            cache: self,
            taken: std::cell::Cell::new(0),
        };
        match parse(&room)? {
            Parsed::Share(v) => {
                let v = Arc::new(v);
                // The room stays occupied until the last job of the file is finished.
                slot.bytes
                    .fetch_add(room.taken.replace(0), Ordering::AcqRel);
                *state = State::Ready(v.clone());
                Ok(Some(v))
            }
            Parsed::Private(v) => Ok(Some(Arc::new(v))),
            Parsed::Decline => {
                *state = State::Declined;
                Ok(None)
            }
            Parsed::DeclineWith(v) => {
                *state = State::Declined;
                Ok(Some(Arc::new(v)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(n: u64) -> impl FnOnce(&Room<'_>) -> Result<Parsed<Vec<u8>>, ()> {
        move |room| {
            Ok(if room.grow(n) {
                Parsed::Share(vec![0; n as usize])
            } else {
                Parsed::Decline
            })
        }
    }

    #[test]
    fn parses_once_and_frees_with_the_last_job() {
        let cache = ParseCache::new(["a", "a", "a", "b"], 100);
        let mut parses = 0;
        for _ in 0..3 {
            let v = cache
                .get("a", "", |room| {
                    parses += 1;
                    share(40)(room)
                })
                .expect("ok");
            assert_eq!(v.map(|v| v.len()), Some(40));
        }
        assert_eq!(parses, 1);
        assert_eq!(cache.used(), 40);
        // Only one job: not registered, the reader is not called at all.
        assert!(
            cache
                .get("b", "", |_| -> Result<Parsed<Vec<u8>>, ()> {
                    panic!("not registered")
                })
                .expect("ok")
                .is_none()
        );
        cache.release("a");
        cache.release("a");
        assert_eq!(cache.used(), 40);
        cache.release("a");
        assert_eq!(cache.used(), 0);
        assert!(cache.get("a", "", share(1)).expect("ok").is_none());
    }

    #[test]
    fn over_budget_is_declined_and_errors_are_not_kept() {
        let cache = ParseCache::new(["a", "a", "c", "c"], 100);
        assert!(cache.get("a", "x", share(80)).expect("ok").is_some());
        // No more room: rejected, and permanently (no second attempt per job).
        assert!(cache.get("c", "", share(80)).expect("ok").is_none());
        assert!(cache.get("c", "", share(1)).expect("ok").is_none());
        assert_eq!(cache.used(), 80);
        // Rejected, but still there for the reader itself.
        let own = cache
            .get("c", "z", |room| -> Result<Parsed<Vec<u8>>, ()> {
                assert!(!room.grow(80));
                Ok(Parsed::DeclineWith(vec![7; 80]))
            })
            .expect("ok");
        assert_eq!(own.map(|v| v.len()), Some(80));
        assert!(cache.get("c", "z", share(1)).expect("ok").is_none());
        assert_eq!(cache.used(), 80);
        // Another part of the same file: own slot. An error occupies nothing and does not stay.
        let failed: Result<Option<Arc<Vec<u8>>>, &str> = cache.get("a", "y", |room| {
            assert!(room.grow(10));
            Err("kaputt")
        });
        assert_eq!(failed.err(), Some("kaputt"));
        assert_eq!(cache.used(), 80);
        let private = cache
            .get("a", "y", |room| -> Result<Parsed<Vec<u8>>, ()> {
                assert!(room.grow(10));
                Ok(Parsed::Private(vec![1]))
            })
            .expect("ok");
        assert_eq!(private.map(|v| v.len()), Some(1));
        assert_eq!(cache.used(), 80);
        assert!(cache.get("a", "y", share(10)).expect("ok").is_some());
        assert_eq!(cache.used(), 90);
    }

    #[test]
    fn concurrent_jobs_wait_instead_of_parsing_twice() {
        let cache = ParseCache::new(std::iter::repeat_n("a", 8), 1 << 20);
        let parses = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let v = cache
                        .get("a", "", |room| {
                            parses.fetch_add(1, Ordering::Relaxed);
                            std::thread::sleep(std::time::Duration::from_millis(20));
                            share(16)(room)
                        })
                        .expect("ok");
                    assert!(v.is_some());
                    cache.release("a");
                });
            }
        });
        assert_eq!(parses.load(Ordering::Relaxed), 1);
        assert_eq!(cache.used(), 0);
    }
}
