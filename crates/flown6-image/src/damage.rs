//! Damage per file (ADR 0065 addendum 2026-11-27).
//!
//! Containers know which of their ranges were read as zeros (unreadable chunks, I/O errors,
//! missing segments) or fail their stored checksum ([`BlockDevice::damaged_ranges`],
//! [`BlockDevice::damage_in`]). Which *files* that touches is decided while the file is read:
//! [`track`] opens a scope on the calling thread (and hands it on to the read-ahead threads of
//! [`crate::prefetch`]); every read of a container device opened through
//! [`crate::VolumeSource`] goes through [`DamageTracking`], which adds the damaged parts of the
//! range just read to the scope. After hashing a file, the scope holds exactly the damaged device
//! ranges its content (and the file system metadata read for it) came from – regardless of
//! partitions, volume managers, encryption or VM disks in between, because the offsets are
//! those of the container itself.
//!
//! Reads served from a cache above the device (e.g. a decompressed block of a compressed file
//! system shared by several small files) are attributed to the file that loaded them.

use crate::BlockDevice;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

/// At most this many ranges are listed per file; further ones are only counted.
pub const RANGES_PER_FILE: usize = 64;

/// How a damaged range was returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DamageKind {
    /// Unreadable, read as zeros.
    Zeroed,
    /// Returned as stored, but the stored checksum does not match (possibly corrupted).
    Checksum,
}

/// A damaged range of a container device that a file's content was read from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DamagedRange {
    /// Container of the range (`e01`, `raw`, `vmdk` …; for an image inside an image the inner one).
    #[serde(serialize_with = "ser_str")]
    pub device: Arc<str>,
    pub kind: DamageKind,
    /// Device offset and length in bytes.
    pub offset: u64,
    pub len: u64,
}

fn ser_str<S: serde::Serializer>(v: &Arc<str>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(v)
}

/// Damaged ranges touched while reading one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct FileDamage {
    /// Merged ranges, at most [`RANGES_PER_FILE`], in the order found per device and kind.
    pub ranges: Vec<DamagedRange>,
    /// Further ranges not listed.
    pub more: u64,
    /// Bytes read as zeros (all ranges, listed or not).
    pub zeroed_bytes: u64,
    /// Bytes from chunks that fail their stored checksum (all ranges).
    pub checksum_bytes: u64,
}

impl FileDamage {
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty() && self.more == 0
    }

    fn add(&mut self, device: &Arc<str>, kind: DamageKind, offset: u64, len: u64) {
        if len == 0 {
            return;
        }
        let end = offset.saturating_add(len);
        // Merge with every listed range of the same device and kind that overlaps or touches
        // (listed ranges never overlap each other, so the growth is counted exactly once).
        let touches = |r: &DamagedRange| {
            r.kind == kind
                && *r.device == **device
                && offset <= r.offset.saturating_add(r.len)
                && end >= r.offset
        };
        if let Some(first) = self.ranges.iter().position(touches) {
            let (mut start, mut stop, mut had) = (offset, end, 0u64);
            let mut i = first;
            while i < self.ranges.len() {
                if touches(&self.ranges[i]) {
                    let r = if i == first {
                        self.ranges[i].clone()
                    } else {
                        self.ranges.remove(i)
                    };
                    start = start.min(r.offset);
                    stop = stop.max(r.offset.saturating_add(r.len));
                    had = had.saturating_add(r.len);
                    if i != first {
                        continue;
                    }
                }
                i += 1;
            }
            let r = &mut self.ranges[first];
            r.offset = start;
            r.len = stop - start;
            let grown = (stop - start).saturating_sub(had);
            self.count_bytes(kind, grown);
            return;
        }
        self.count_bytes(kind, len);
        if self.ranges.len() < RANGES_PER_FILE {
            self.ranges.push(DamagedRange {
                device: device.clone(),
                kind,
                offset,
                len,
            });
        } else {
            self.more += 1;
        }
    }

    fn count_bytes(&mut self, kind: DamageKind, n: u64) {
        match kind {
            DamageKind::Zeroed => self.zeroed_bytes = self.zeroed_bytes.saturating_add(n),
            DamageKind::Checksum => self.checksum_bytes = self.checksum_bytes.saturating_add(n),
        }
    }

    /// One line for the run report / `errors.jsonl`.
    pub fn message(&self) -> String {
        let list = |kind: DamageKind| -> (usize, String) {
            let v: Vec<String> = self
                .ranges
                .iter()
                .filter(|r| r.kind == kind)
                .map(|r| {
                    format!(
                        "{} bytes {}–{}",
                        r.device,
                        r.offset,
                        r.offset.saturating_add(r.len)
                    )
                })
                .collect();
            let n = v.len();
            let mut s = v.into_iter().take(5).collect::<Vec<_>>().join(", ");
            if n > 5 {
                s.push_str(", …");
            }
            (n, s)
        };
        let mut parts = Vec::new();
        let (nz, lz) = list(DamageKind::Zeroed);
        if self.zeroed_bytes > 0 {
            parts.push(format!(
                "{} bytes read as zeros from unreadable image ranges ({lz})",
                self.zeroed_bytes
            ));
        }
        let (nc, lc) = list(DamageKind::Checksum);
        if self.checksum_bytes > 0 {
            parts.push(format!(
                "{} bytes from image chunks that fail their stored checksum ({lc})",
                self.checksum_bytes
            ));
        }
        let mut msg = format!(
            "file content may be damaged: read from damaged image data: {}",
            parts.join("; ")
        );
        if self.more > 0 {
            msg.push_str(&format!(
                "; {} further range(s) not listed ({} listed)",
                self.more,
                nz + nc
            ));
        }
        msg
    }
}

type Scope = Arc<Mutex<FileDamage>>;

thread_local! {
    static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

/// Runs `f` and returns the damaged container ranges read on this thread (and on the
/// read-ahead threads it starts) meanwhile. Scopes nest: an inner one hides the outer one.
pub fn track<T>(f: impl FnOnce() -> T) -> (T, FileDamage) {
    let scope: Scope = Arc::default();
    let out = with_scope(Some(scope.clone()), f);
    let damage = match scope.lock() {
        Ok(mut d) => std::mem::take(&mut *d),
        Err(p) => std::mem::take(&mut *p.into_inner()),
    };
    (out, damage)
}

/// The scope of this thread, for handing it on to helper threads ([`with_scope`]).
pub(crate) fn current() -> Option<Scope> {
    SCOPE.with(|s| s.borrow().clone())
}

/// Runs `f` with `scope` as this thread's scope (restored afterwards, also on a panic).
pub(crate) fn with_scope<T>(scope: Option<Scope>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Scope>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            SCOPE.with(|s| *s.borrow_mut() = prev);
        }
    }
    let prev = SCOPE.with(|s| std::mem::replace(&mut *s.borrow_mut(), scope));
    let _restore = Restore(prev);
    f()
}

/// Adds a damaged range of `device` to the scope of this thread (if one is open).
pub(crate) fn report(device: &Arc<str>, kind: DamageKind, offset: u64, len: u64) {
    if let Some(scope) = current()
        && let Ok(mut d) = scope.lock()
    {
        d.add(device, kind, offset, len);
    }
}

fn active() -> bool {
    SCOPE.with(|s| s.borrow().is_some())
}

/// Container device wrapper that reports the damaged parts of each read to the scope of the
/// reading thread ([`track`]). Without an open scope it only passes reads through.
pub struct DamageTracking {
    inner: Arc<dyn BlockDevice>,
    label: Arc<str>,
}

impl DamageTracking {
    pub fn new(inner: Arc<dyn BlockDevice>, label: &str) -> DamageTracking {
        DamageTracking {
            inner,
            label: Arc::from(label),
        }
    }
}

impl BlockDevice for DamageTracking {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read_at(offset, buf)?;
        if n > 0 && active() {
            let mut hits: Vec<(u64, u64, DamageKind)> = Vec::new();
            self.inner
                .damage_in(offset, n as u64, &mut |o, l, k| hits.push((o, l, k)));
            for (o, l, k) in hits {
                report(&self.label, k, o, l);
            }
        }
        Ok(n)
    }

    fn session_starts(&self) -> Vec<u64> {
        self.inner.session_starts()
    }

    fn warnings(&self) -> Vec<String> {
        self.inner.warnings()
    }

    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        self.inner.damaged_ranges()
    }

    fn damage_in(&self, offset: u64, len: u64, out: &mut dyn FnMut(u64, u64, DamageKind)) {
        self.inner.damage_in(offset, len, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_and_are_bounded() {
        let dev: Arc<str> = Arc::from("e01");
        let mut d = FileDamage::default();
        d.add(&dev, DamageKind::Zeroed, 100, 50);
        d.add(&dev, DamageKind::Zeroed, 120, 50); // overlaps: +20
        d.add(&dev, DamageKind::Zeroed, 170, 10); // touches: +10
        d.add(&dev, DamageKind::Checksum, 100, 32);
        assert_eq!(d.ranges.len(), 2);
        // A range bridging two listed ones joins them; bytes stay exact.
        let mut b = FileDamage::default();
        b.add(&dev, DamageKind::Zeroed, 0, 10);
        b.add(&dev, DamageKind::Zeroed, 20, 10);
        b.add(&dev, DamageKind::Zeroed, 5, 20);
        b.add(&dev, DamageKind::Zeroed, 0, 30); // read again: nothing new
        assert_eq!(b.ranges.len(), 1);
        assert_eq!(
            (b.ranges[0].offset, b.ranges[0].len, b.zeroed_bytes),
            (0, 30, 30)
        );
        assert_eq!((d.ranges[0].offset, d.ranges[0].len), (100, 80));
        assert_eq!((d.zeroed_bytes, d.checksum_bytes), (80, 32));
        for i in 0..(RANGES_PER_FILE as u64 + 5) {
            d.add(&dev, DamageKind::Zeroed, 10_000 + i * 100, 10);
        }
        assert_eq!(d.ranges.len(), RANGES_PER_FILE);
        assert_eq!(d.more, 7);
        let m = d.message();
        assert!(m.contains("bytes read as zeros") && m.contains("e01 bytes 100–180"));
        assert!(m.contains("fail their stored checksum") && m.contains("7 further range(s)"));
    }

    #[test]
    fn scope_is_per_thread_and_restored() {
        let (_, outer) = track(|| {
            assert!(active());
            let (_, inner) = track(|| {
                current().expect("scope").lock().expect("lock").add(
                    &Arc::from("raw"),
                    DamageKind::Zeroed,
                    0,
                    1,
                );
                std::thread::spawn(|| assert!(!active()))
                    .join()
                    .expect("join");
            });
            assert_eq!(inner.zeroed_bytes, 1);
        });
        assert!(outer.is_empty());
        assert!(!active());
    }
}
