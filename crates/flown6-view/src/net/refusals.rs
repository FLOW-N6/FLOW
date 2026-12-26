//! Refused requests in the node audit log without flooding it (ADR 0079, addendum 2026-12-26).
//!
//! The first refusal is a line of its own, written at once. Further ones of the same kind (same
//! session and address, same case, same kind of request) within [`WINDOW`] are only counted and
//! become one further line with their number and the time of the first and the last. That line is
//! written when the window ends, when the session ends, when browser access is switched off and
//! when the program ends in an orderly way. Written lines are never changed.
//!
//! Memory is bounded: at most [`MAX_GROUPS`] groups, at most [`MAX_KINDS`] kinds of request per
//! session and case (the caller chooses the path, so further ones share one group).

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Repeats within this time after the first refusal become one line.
const WINDOW: Duration = Duration::from_secs(600);
/// A line that could not be written is tried again after this time; its count goes on.
const RETRY: Duration = Duration::from_secs(60);
const MAX_GROUPS: usize = 1024;
const MAX_KINDS: usize = 16;
/// Kind of request for everything beyond [`MAX_KINDS`].
const OTHER: &str = "other";

/// What makes two refusals the same.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Refusal {
    /// `<config>/net`: where the audit log lies.
    pub dir: PathBuf,
    /// Hash of the session's token; not written.
    pub session: String,
    pub user: String,
    pub ip: Option<IpAddr>,
    pub case: PathBuf,
    /// [`kind_of`]
    pub request: String,
}

/// Refusals counted but not in the log yet; times in seconds since 1970 (UTC).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Repeats {
    pub count: u64,
    pub first: u64,
    pub last: u64,
}

impl Repeats {
    fn add(&mut self, o: Repeats) {
        if o.count == 0 {
            return;
        }
        if self.count == 0 {
            *self = o;
            return;
        }
        self.count = self.count.saturating_add(o.count);
        self.first = self.first.min(o.first);
        self.last = self.last.max(o.last);
    }
}

struct Group {
    ends: Instant,
    repeats: Repeats,
}

/// Method and area of the request (`POST api/tags`): IDs and other parts the caller chooses freely
/// are left out.
pub(super) fn kind_of(method: &axum::http::Method, rest: &str) -> String {
    let mut parts = rest.split('/');
    let area = [parts.next(), parts.next()]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    let plain = |s: &str| {
        s.len() <= 48
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
    };
    if plain(&area) && plain(method.as_str()) {
        format!("{method} {area}")
    } else {
        OTHER.to_string()
    }
}

/// Writes a line: `None` = a single refusal, `Some` = the summary. Returns whether it is written.
type Write = fn(&Refusal, Option<Repeats>) -> bool;

/// The groups; `write` and the times are parameters for the tests.
struct Refusals {
    groups: Mutex<HashMap<Refusal, Group>>,
    /// Held from taking groups out until they are written, so that a flush at the end of the
    /// program waits for one that is under way.
    writing: Mutex<()>,
    write: Write,
    window: Duration,
    max_groups: usize,
}

impl Refusals {
    fn lock(&self) -> MutexGuard<'_, HashMap<Refusal, Group>> {
        self.groups.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a refusal: as a line now, or as a repeat. A repeat never waits for the disk.
    fn refuse(&self, mut r: Refusal, now: Instant, unix: u64) {
        let one = Repeats {
            count: 1,
            first: unix,
            last: unix,
        };
        let mut done = Vec::new();
        if let Some(x) = self.lock().get_mut(&r)
            && now < x.ends
        {
            x.repeats.add(one);
            return;
        }
        let _writing = self.writing();
        {
            let mut g = self.lock();
            if !g.contains_key(&r) {
                let kinds = g
                    .keys()
                    .filter(|k| k.session == r.session && k.case == r.case && k.dir == r.dir)
                    .count();
                if kinds >= MAX_KINDS {
                    r.request = OTHER.to_string();
                }
            }
            match g.get_mut(&r) {
                Some(x) if now < x.ends => {
                    x.repeats.add(one);
                    return;
                }
                // The window is over, its line is not written yet: before the new one.
                Some(_) => done.extend(g.remove(&r).map(|x| (r.clone(), x))),
                None => {}
            }
            if g.len() >= self.max_groups {
                // Room: a group without repeats has nothing to say, else the one ending first.
                let first = g
                    .iter()
                    .min_by_key(|(_, x)| (x.repeats.count > 0, x.ends))
                    .map(|(k, _)| k.clone());
                done.extend(first.and_then(|k| g.remove_entry(&k)));
            }
            g.insert(
                r.clone(),
                Group {
                    ends: now + self.window,
                    repeats: Repeats::default(),
                },
            );
        }
        self.finish(done, now);
        if !(self.write)(&r, None) {
            // Not in the log: counted, so that the summary has it.
            self.count(&r, one, now);
        }
    }

    /// Adds `n` to a group, which is created if it is gone.
    fn count(&self, r: &Refusal, n: Repeats, now: Instant) {
        self.lock()
            .entry(r.clone())
            .or_insert(Group {
                ends: now + RETRY,
                repeats: Repeats::default(),
            })
            .repeats
            .add(n);
    }

    /// Writes the summaries of groups taken out; one that cannot be written stays counted.
    fn finish(&self, done: Vec<(Refusal, Group)>, now: Instant) -> bool {
        let mut all = true;
        for (r, g) in done {
            if g.repeats.count > 0 && !(self.write)(&r, Some(g.repeats)) {
                self.count(&r, g.repeats, now);
                all = false;
            }
        }
        all
    }

    /// Writes the summaries of all groups `which` selects, in the order of their first repeat.
    fn flush(&self, now: Instant, which: impl Fn(&Refusal, &Group) -> bool) -> bool {
        let _writing = self.writing();
        let mut done: Vec<(Refusal, Group)> = {
            let mut g = self.lock();
            let keys: Vec<Refusal> = g
                .iter()
                .filter(|(r, x)| which(r, x))
                .map(|(r, _)| r.clone())
                .collect();
            keys.iter().filter_map(|k| g.remove_entry(k)).collect()
        };
        done.sort_by(|(a, x), (b, y)| {
            (x.repeats.first, &a.user, &a.case, &a.request).cmp(&(
                y.repeats.first,
                &b.user,
                &b.case,
                &b.request,
            ))
        });
        self.finish(done, now)
    }

    fn next_end(&self) -> Option<Instant> {
        self.lock().values().map(|g| g.ends).min()
    }
}

static REFUSALS: std::sync::LazyLock<Refusals> = std::sync::LazyLock::new(|| Refusals {
    groups: Mutex::new(HashMap::new()),
    writing: Mutex::new(()),
    write: super::browser::write_refusal,
    window: WINDOW,
    max_groups: MAX_GROUPS,
});
/// Whether the thread that ends the windows runs.
static TIMER: Mutex<bool> = Mutex::new(false);

/// Records a refused request; waits for the disk when it writes.
pub(super) fn refuse(r: Refusal) {
    REFUSALS.refuse(r, Instant::now(), super::browser::unix_now());
    let mut running = TIMER.lock().unwrap_or_else(|e| e.into_inner());
    if !*running {
        *running = std::thread::Builder::new()
            .name("flown6-refusals".into())
            .spawn(end_windows)
            .is_ok();
    }
}

/// Ends the windows as they run out; the thread ends when no group is left.
fn end_windows() {
    loop {
        let next = {
            // Asked under the lock `refuse` takes after inserting: no group is overlooked.
            let mut running = TIMER.lock().unwrap_or_else(|e| e.into_inner());
            let Some(next) = REFUSALS.next_end() else {
                *running = false;
                return;
            };
            next
        };
        // At most `RETRY`: a group whose line failed ends earlier than the others.
        std::thread::sleep(next.saturating_duration_since(Instant::now()).min(RETRY));
        let now = Instant::now();
        REFUSALS.flush(now, |_, g| g.ends <= now);
    }
}

/// The session ends: its repeats go into the log now.
pub(super) fn flush_session(session: &str) {
    REFUSALS.flush(Instant::now(), |r, _| r.session == session);
}

/// Browser access of this node ends.
pub(super) fn flush_dir(dir: &Path) {
    REFUSALS.flush(Instant::now(), |r, _| r.dir == dir);
}

/// The program ends in an orderly way.
pub(crate) fn flush_all() {
    REFUSALS.flush(Instant::now(), |_, _| true);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        static LINES: RefCell<Vec<(String, Option<Repeats>)>> = const { RefCell::new(Vec::new()) };
        static BROKEN: Cell<bool> = const { Cell::new(false) };
    }

    fn write(r: &Refusal, n: Option<Repeats>) -> bool {
        if BROKEN.get() {
            return false;
        }
        LINES.with_borrow_mut(|l| l.push((format!("{} {}", r.session, r.request), n)));
        true
    }

    fn lines() -> Vec<(String, Option<Repeats>)> {
        LINES.take()
    }

    fn refusals(max_groups: usize) -> Refusals {
        Refusals {
            groups: Mutex::new(HashMap::new()),
            writing: Mutex::new(()),
            write,
            window: WINDOW,
            max_groups,
        }
    }

    fn r(session: &str, request: &str) -> Refusal {
        Refusal {
            dir: "cfg".into(),
            session: session.into(),
            user: "anna".into(),
            ip: None,
            case: "case.db".into(),
            request: request.into(),
        }
    }

    const fn n(count: u64, first: u64, last: u64) -> Option<Repeats> {
        Some(Repeats { count, first, last })
    }

    #[test]
    fn repeats_become_one_line_and_the_next_window_starts_anew() {
        let x = refusals(10);
        let t = Instant::now();
        x.refuse(r("s", "a"), t, 100);
        assert_eq!(lines(), [("s a".into(), None)], "at once");
        for i in 1..=5 {
            x.refuse(r("s", "a"), t + Duration::from_secs(i), 100 + i);
        }
        x.refuse(r("s", "b"), t, 103);
        x.refuse(r("z", "a"), t, 104);
        assert_eq!(lines(), [("s b".into(), None), ("z a".into(), None)]);
        // The window is over before the timer came: summary, then the new single line.
        x.refuse(r("s", "a"), t + WINDOW, 700);
        assert_eq!(
            lines(),
            [("s a".into(), n(5, 101, 105)), ("s a".into(), None)]
        );
        // Groups without repeats leave no line.
        assert!(x.flush(t, |_, _| true));
        assert_eq!(lines(), []);
        assert!(x.lock().is_empty());
    }

    #[test]
    fn ending_a_session_writes_only_its_repeats() {
        let x = refusals(10);
        let t = Instant::now();
        for s in ["s", "z"] {
            x.refuse(r(s, "a"), t, 1);
            x.refuse(r(s, "a"), t, 2);
        }
        lines();
        x.flush(t, |r, _| r.session == "s");
        assert_eq!(lines(), [("s a".into(), n(1, 2, 2))]);
        x.flush(t, |_, _| true);
        assert_eq!(lines(), [("z a".into(), n(1, 2, 2))]);
    }

    #[test]
    fn memory_is_bounded_and_nothing_is_lost() {
        let x = refusals(20);
        let t = Instant::now();
        let mut sent = 0;
        for i in 0..200u64 {
            for _ in 0..3 {
                let at = t + Duration::from_millis(sent);
                x.refuse(r(&format!("s{}", i % 50), &format!("k{i}")), at, sent);
                sent += 1;
            }
            assert!(x.lock().len() <= 20);
        }
        x.flush(t, |_, _| true);
        let total: u64 = lines().iter().map(|l| l.1.map_or(1, |r| r.count)).sum();
        assert_eq!(total, sent);
        // One session asking for ever new paths.
        for i in 0..100 {
            x.refuse(r("s", &format!("k{i}")), t, i);
        }
        assert!(x.lock().len() <= MAX_KINDS + 1);
        x.flush(t, |_, _| true);
        let l = lines();
        assert_eq!(l.len(), MAX_KINDS + 2);
        assert_eq!(l.last().unwrap().0, "s other");
        assert_eq!(
            l.iter().map(|l| l.1.map_or(1, |r| r.count)).sum::<u64>(),
            100
        );
    }

    #[test]
    fn a_log_that_cannot_be_written_keeps_the_count() {
        let x = refusals(10);
        let t = Instant::now();
        BROKEN.set(true);
        x.refuse(r("s", "a"), t, 1);
        x.refuse(r("s", "a"), t, 2);
        assert!(!x.flush(t, |_, _| true));
        BROKEN.set(false);
        assert!(x.flush(t, |_, _| true));
        assert_eq!(lines(), [("s a".into(), n(2, 1, 2))]);
    }

    #[test]
    fn kinds_leave_out_what_the_caller_chooses() {
        use axum::http::Method;
        assert_eq!(kind_of(&Method::POST, "api/tags"), "POST api/tags");
        assert_eq!(kind_of(&Method::DELETE, "api/notes/17"), "DELETE api/notes");
        assert_eq!(kind_of(&Method::POST, "api/%0a/x"), OTHER);
        assert_eq!(kind_of(&Method::POST, &"x".repeat(100)), OTHER);
    }
}
