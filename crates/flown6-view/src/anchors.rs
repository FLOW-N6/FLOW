//! Seek anchors for deep pages of time-sorted lists (ADR 0067).
//!
//! `LIMIT … OFFSET n` walks `n` index entries: with the default list of a large fall (tens of
//! millions of records, `dedupe` + `fileOnce`) a page in the middle took 1.5 s. One pass in the
//! background remembers the sort key of every [`STEP`]th row; a deep page then starts at the
//! nearest anchor and skips at most `STEP` rows.
//!
//! Order: `a.ts DESC, a.id DESC` (the default), rows without time last (SQLite sorts NULL last in
//! descending order). The anchors depend only on the WHERE clause and the revision, both are in
//! the key.

use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Distance between two anchors (rows).
pub const STEP: i64 = 8192;
/// Below this many rows in the list no anchors are built (a plain OFFSET is fast enough).
pub const MIN_ROWS: i64 = 200_000;
const CAPACITY: usize = 16;

/// Anchors of one list.
#[derive(Debug, Default)]
pub struct Anchors {
    /// Rows with a time (they come first).
    pub n_timed: i64,
    /// `timed[k]` = (ts, id) of the row at position `(k + 1) * STEP`.
    pub timed: Vec<(i64, i64)>,
    /// `untimed[k]` = id of the row at position `n_timed + (k + 1) * STEP`.
    pub untimed: Vec<i64>,
}

/// Where a page starts: extra WHERE clause, its values and the remaining offset.
#[derive(Debug, PartialEq)]
pub struct Seek {
    pub clause: String,
    pub values: Vec<Value>,
    pub skip: i64,
    /// The page lies in the timed part (rows without time may follow).
    pub timed: bool,
}

impl Anchors {
    /// Starting point for the row at position `offset`.
    pub fn seek(&self, offset: i64) -> Seek {
        if offset < self.n_timed {
            let k = (offset / STEP).min(self.timed.len() as i64);
            if k == 0 {
                return Seek {
                    clause: "a.ts IS NOT NULL".into(),
                    values: vec![],
                    skip: offset,
                    timed: true,
                };
            }
            let (ts, id) = self.timed[(k - 1) as usize];
            Seek {
                clause: "a.ts <= ? AND (a.ts < ? OR a.id <= ?)".into(),
                values: vec![Value::Integer(ts), Value::Integer(ts), Value::Integer(id)],
                skip: offset - k * STEP,
                timed: true,
            }
        } else {
            let r = offset - self.n_timed;
            let k = (r / STEP).min(self.untimed.len() as i64);
            if k == 0 {
                return Seek {
                    clause: "a.ts IS NULL".into(),
                    values: vec![],
                    skip: r,
                    timed: false,
                };
            }
            Seek {
                clause: "a.ts IS NULL AND a.id <= ?".into(),
                values: vec![Value::Integer(self.untimed[(k - 1) as usize])],
                skip: r - k * STEP,
                timed: false,
            }
        }
    }
}

enum Slot {
    Building,
    Ready(Arc<Anchors>),
}

/// Slots by key and the finished keys in order of completion (oldest are dropped).
type Slots = (HashMap<String, Slot>, VecDeque<String>);

/// Anchors per list; at most one is built at a time.
#[derive(Clone, Default)]
pub struct AnchorCache {
    inner: Arc<Mutex<Slots>>,
}

impl AnchorCache {
    pub fn get(&self, key: &str) -> Option<Arc<Anchors>> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match g.0.get(key) {
            Some(Slot::Ready(a)) => Some(a.clone()),
            _ => None,
        }
    }

    /// Starts building the anchors for `key` in the background, unless they exist or another
    /// list is being built. `sql` returns `ts, id` in list order.
    pub fn start(
        &self,
        key: String,
        conn: impl FnOnce() -> Option<Connection>,
        sql: String,
        values: Vec<Value>,
        stop: Arc<AtomicBool>,
    ) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.0.contains_key(&key) || g.0.values().any(|s| matches!(s, Slot::Building)) {
                return;
            }
            g.0.insert(key.clone(), Slot::Building);
        }
        let Some(c) = conn() else {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .0
                .remove(&key);
            return;
        };
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("seek-anchors".into())
            .spawn(move || {
                // A pass reads the whole list: only while the user is not waiting for a request.
                crate::activity::wait_quiet(std::time::Duration::from_millis(1500), &|| {
                    stop.load(Ordering::Relaxed)
                });
                // A panic in the pass must not leave the slot "building": that would block seek
                // anchors of every list until the case is opened again.
                let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    build(&c, &sql, &values, &stop)
                }))
                .ok()
                .flatten();
                let mut g = me.inner.lock().unwrap_or_else(|e| e.into_inner());
                match built {
                    Some(a) => {
                        g.0.insert(key.clone(), Slot::Ready(Arc::new(a)));
                        g.1.push_back(key);
                        while g.1.len() > CAPACITY {
                            if let Some(old) = g.1.pop_front() {
                                g.0.remove(&old);
                            }
                        }
                    }
                    None => {
                        g.0.remove(&key);
                    }
                }
            });
        if spawned.is_err() {
            // Thread not started: forget the slot so that a later request tries again.
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.0.retain(|_, s| !matches!(s, Slot::Building));
        }
    }
}

/// One pass over the list; `None` on error or stop.
pub fn build(c: &Connection, sql: &str, values: &[Value], stop: &AtomicBool) -> Option<Anchors> {
    let mut stmt = c.prepare(sql).ok()?;
    let mut rows = stmt.query(params_from_iter(values.iter())).ok()?;
    let mut a = Anchors::default();
    let mut i: i64 = 0;
    let mut timed_end: Option<i64> = None;
    while let Some(r) = rows.next().ok()? {
        if i % 65_536 == 0 {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            // Pause while requests run (the read transaction stays open).
            crate::activity::wait_quiet(std::time::Duration::from_millis(500), &|| {
                stop.load(Ordering::Relaxed)
            });
        }
        let ts: Option<i64> = r.get(0).ok()?;
        let id: i64 = r.get(1).ok()?;
        match (ts, timed_end) {
            (Some(ts), None) => {
                if i > 0 && i % STEP == 0 {
                    a.timed.push((ts, id));
                }
            }
            (None, None) => timed_end = Some(i),
            (Some(_), Some(_)) => return None, // not the expected order
            (None, Some(_)) => {}
        }
        if let Some(n) = timed_end {
            let r = i - n;
            if r > 0 && r % STEP == 0 {
                a.untimed.push(id);
            }
        }
        i += 1;
    }
    a.n_timed = timed_end.unwrap_or(i);
    Some(a)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn seek_finds_the_nearest_anchor_before_the_offset() {
        let a = Anchors {
            n_timed: 3 * STEP + 5,
            timed: vec![(30, 7), (20, 9), (10, 4)],
            untimed: vec![99],
        };
        assert_eq!(a.seek(10).skip, 10);
        let s = a.seek(STEP * 2 + 3);
        assert_eq!(s.skip, 3);
        assert_eq!(s.values[0], Value::Integer(20));
        let s = a.seek(3 * STEP + 4);
        assert!(s.timed);
        assert_eq!(s.skip, 4);
        let s = a.seek(3 * STEP + 5);
        assert!(!s.timed);
        assert_eq!(s.skip, 0);
        let s = a.seek(4 * STEP + 6);
        assert_eq!(s.values, vec![Value::Integer(99)]);
        assert_eq!(s.skip, 1);
    }

    #[test]
    fn anchored_pages_equal_offset_pages() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE artifacts(id INTEGER PRIMARY KEY, ts INTEGER, k INTEGER);
             CREATE INDEX artifacts_ts ON artifacts(ts);",
        )
        .unwrap();
        // 3.5 steps with time (many equal times), 1.5 steps without; every 7th filtered out.
        let n = 5 * STEP;
        let tx = c.unchecked_transaction().unwrap();
        for i in 1..=n {
            let ts = if i % 10 < 7 { Some(i / 50) } else { None };
            tx.execute(
                "INSERT INTO artifacts VALUES (?, ?, ?)",
                rusqlite::params![i, ts, i % 7],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let w = "a.k <> ?";
        let wv = vec![Value::Integer(3)];
        let a = build(
            &c,
            &format!("SELECT a.ts, a.id FROM artifacts a WHERE {w} ORDER BY a.ts DESC, a.id DESC"),
            &wv,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!a.timed.is_empty() && !a.untimed.is_empty());
        let ids = |sql: &str, v: &[Value]| -> Vec<i64> {
            let mut st = c.prepare(sql).unwrap();
            st.query_map(params_from_iter(v.iter()), |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let take = 300;
        for offset in [
            STEP,
            STEP + 1,
            2 * STEP - 7,
            a.n_timed - 10,
            a.n_timed,
            a.n_timed + STEP + 3,
            4 * STEP,
        ] {
            let want = ids(
                &format!(
                    "SELECT a.id FROM artifacts a WHERE {w} ORDER BY a.ts DESC, a.id DESC LIMIT {take} OFFSET {offset}"
                ),
                &wv,
            );
            let mut got = vec![];
            let seek = a.seek(offset);
            let timed = seek.timed;
            for s in std::iter::once(seek).chain(timed.then(|| a.seek(a.n_timed))) {
                let order = if s.timed {
                    "a.ts DESC, a.id DESC"
                } else {
                    "a.id DESC"
                };
                let mut v = wv.clone();
                v.extend(s.values);
                got.extend(ids(
                    &format!(
                        "SELECT a.id FROM artifacts a WHERE {w} AND {} ORDER BY {order} LIMIT {} OFFSET {}",
                        s.clause,
                        take - got.len() as i64,
                        s.skip
                    ),
                    &v,
                ));
                if got.len() as i64 >= take {
                    break;
                }
            }
            assert_eq!(got, want, "offset {offset}");
        }
    }
}
