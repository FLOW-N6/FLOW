//! Parallel read-ahead of a large file: several threads read (and decompress, e.g. E01)
//! separate sections through their own handles; the consumer gets the bytes in file order
//! as an ordinary `Read`. A single reader is limited by latency and decompression for
//! container images (measured: E01 via WSL about 130 MB/s per reader).

use crate::ReadSeek;
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

/// Section size.
const SEGMENT: u64 = 4 << 20;

struct State {
    ready: BTreeMap<u64, io::Result<Vec<u8>>>,
    /// Next section the consumer needs.
    consumed: u64,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    next: AtomicU64,
    /// At most this many sections lie ready after reading (memory limit).
    window: u64,
    /// Section buffers the consumer is done with, for the readers to fill again (instead of
    /// allocating and page-faulting in 4 MiB per section).
    spare: Mutex<Vec<Vec<u8>>>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.cv.notify_all();
    }
}

/// Reads the file of size `size` ahead with `readers` threads and hands it to `f` as `Read`.
/// `open` opens a separate handle per reader. The result is the same as reading sequentially up
/// to EOF: if the file is longer than stated, the bytes after the last section are streamed from
/// one more handle on the consumer side, so memory stays bounded by the read-ahead window (each
/// section holds at most [`SEGMENT`] bytes) however wrong `size` is.
pub fn read_with<'a, T>(
    open: &(dyn Fn() -> io::Result<Box<dyn ReadSeek + 'a>> + Sync),
    size: u64,
    readers: usize,
    f: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    let segments = size.div_ceil(SEGMENT).max(1);
    let readers = (readers as u64).clamp(1, segments) as usize;
    let sh = Shared {
        state: Mutex::new(State {
            ready: BTreeMap::new(),
            consumed: 0,
            stop: false,
        }),
        cv: Condvar::new(),
        next: AtomicU64::new(0),
        window: 2 * readers as u64,
        spare: Mutex::new(Vec::new()),
    };
    // The readers report damaged container ranges to the file being read (ADR 0065
    // addendum 2026-11-27, [`crate::damage`]).
    let scope = crate::damage::current();
    std::thread::scope(|s| {
        for _ in 0..readers {
            let scope = scope.clone();
            s.spawn(|| crate::damage::with_scope(scope, || reader(&sh, open, segments)));
        }
        let mut r = Ordered {
            sh: &sh,
            open,
            segments,
            buf: Vec::new(),
            pos: 0,
            done: false,
            tail: None,
        };
        let out = f(&mut r);
        sh.stop();
        out
    })
}

fn reader<'a>(
    sh: &Shared,
    open: &(dyn Fn() -> io::Result<Box<dyn ReadSeek + 'a>> + Sync),
    segments: u64,
) {
    let mut handle: Option<Box<dyn ReadSeek + 'a>> = None;
    loop {
        let i = sh.next.fetch_add(1, Ordering::Relaxed);
        if i >= segments {
            return;
        }
        {
            let mut st = sh.lock();
            while !st.stop && i >= st.consumed + sh.window {
                st = sh.cv.wait(st).unwrap_or_else(|p| p.into_inner());
            }
            if st.stop {
                return;
            }
        }
        // A panic in a reader (e.g. in container code) must not leave the consumer waiting
        // forever for this section: catch it and queue it as an error.
        let data = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let h = match &mut handle {
                Some(h) => h,
                None => handle.insert(open()?),
            };
            h.seek(SeekFrom::Start(i * SEGMENT))?;
            let mut buf = sh
                .spare
                .lock()
                .ok()
                .and_then(|mut s| s.pop())
                .unwrap_or_else(|| Vec::with_capacity(SEGMENT as usize));
            buf.clear();
            // Every section, the last one too, is capped at SEGMENT bytes: a stated size far too
            // small must not pull the rest of the file into one buffer (the consumer streams it).
            h.take(SEGMENT).read_to_end(&mut buf)?;
            Ok(buf)
        }));
        let (data, panicked) = match data {
            Ok(d) => (d, false),
            Err(_) => (
                Err(io::Error::other(format!(
                    "read-ahead reader crashed at section {i}"
                ))),
                true,
            ),
        };
        sh.lock().ready.insert(i, data);
        sh.cv.notify_all();
        if panicked {
            return;
        }
    }
}

/// Consumer side: returns the sections in order.
struct Ordered<'s, 'a> {
    sh: &'s Shared,
    open: &'s (dyn Fn() -> io::Result<Box<dyn ReadSeek + 'a>> + Sync),
    segments: u64,
    buf: Vec<u8>,
    pos: usize,
    done: bool,
    /// Handle for the bytes after the last section (file longer than stated), read directly.
    tail: Option<Box<dyn ReadSeek + 'a>>,
}

impl Read for Ordered<'_, '_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            if let Some(t) = &mut self.tail {
                return t.read(out);
            }
            if self.done {
                return Ok(0);
            }
            let mut st = self.sh.lock();
            let i = st.consumed;
            if i >= self.segments {
                drop(st);
                self.done = true;
                // The last section was full: the file may go on past the stated size. Stream
                // the rest sequentially instead of buffering it.
                if (self.buf.len() as u64) == SEGMENT {
                    let mut h = (self.open)()?;
                    h.seek(SeekFrom::Start(self.segments * SEGMENT))?;
                    self.tail = Some(h);
                    continue;
                }
                return Ok(0);
            }
            let seg = loop {
                if let Some(seg) = st.ready.remove(&i) {
                    break seg;
                }
                st = self.sh.cv.wait(st).unwrap_or_else(|p| p.into_inner());
            };
            st.consumed += 1;
            drop(st);
            self.sh.cv.notify_all();
            let seg = seg?;
            // A short section before the last one means: file shorter than stated.
            if (seg.len() as u64) < SEGMENT && i + 1 < self.segments {
                self.done = true;
            }
            let old = std::mem::replace(&mut self.buf, seg);
            if old.capacity() >= SEGMENT as usize
                && let Ok(mut spare) = self.sh.spare.lock()
                && spare.len() < self.sh.window as usize
            {
                spare.push(old);
            }
            self.pos = 0;
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn same_bytes_as_sequential() {
        let data: Vec<u8> = (0..(3 * SEGMENT as usize + 12345))
            .map(|i| (i * 7 % 253) as u8)
            .collect();
        let open = || -> io::Result<Box<dyn ReadSeek>> { Ok(Box::new(Cursor::new(data.clone()))) };
        for readers in [1, 3, 8] {
            let got = read_with(&open, data.len() as u64, readers, |r| {
                let mut v = Vec::new();
                r.read_to_end(&mut v)?;
                Ok(v)
            })
            .expect("read");
            assert_eq!(got, data, "readers {readers}");
        }
        // Size stated too small: the rest is read anyway (streamed, not buffered).
        for stated in [1, SEGMENT, SEGMENT + 1] {
            let got = read_with(&open, stated, 4, |r| {
                let mut v = Vec::new();
                r.read_to_end(&mut v)?;
                Ok(v)
            })
            .expect("read");
            assert_eq!(got, data, "stated {stated}");
        }
        // Exact multiple of the section size: no extra bytes appear.
        let exact = &data[..2 * SEGMENT as usize];
        let open_exact =
            || -> io::Result<Box<dyn ReadSeek>> { Ok(Box::new(Cursor::new(exact.to_vec()))) };
        let got = read_with(&open_exact, exact.len() as u64, 3, |r| {
            let mut v = Vec::new();
            r.read_to_end(&mut v)?;
            Ok(v)
        })
        .expect("read");
        assert_eq!(got, exact);
        // The consumer aborting ends the readers.
        let first = read_with(&open, data.len() as u64, 4, |r| {
            let mut b = [0u8; 10];
            r.read_exact(&mut b)?;
            Ok(b)
        })
        .expect("read");
        assert_eq!(&first[..], &data[..10]);
    }

    /// Reader that panics while reading.
    struct Boom;
    impl Read for Boom {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("boom");
        }
    }
    impl Seek for Boom {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }

    /// The read-ahead threads report damaged ranges to the scope of the file being read
    /// (ADR 0065 addendum 2026-11-27).
    #[test]
    fn readers_report_damage_to_the_callers_scope() {
        let data = vec![7u8; 3 * SEGMENT as usize];
        let open = || -> io::Result<Box<dyn ReadSeek + '_>> {
            struct Noting<'a>(io::Cursor<&'a [u8]>);
            impl Read for Noting<'_> {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                    let at = self.0.position();
                    let n = self.0.read(buf)?;
                    crate::damage::report(
                        &std::sync::Arc::from("raw"),
                        crate::damage::DamageKind::Zeroed,
                        at,
                        n as u64,
                    );
                    Ok(n)
                }
            }
            impl Seek for Noting<'_> {
                fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
                    self.0.seek(p)
                }
            }
            Ok(Box::new(Noting(io::Cursor::new(data.as_slice()))))
        };
        let (n, damage) = crate::damage::track(|| {
            read_with(&open, data.len() as u64, 3, |r| {
                io::copy(r, &mut io::sink())
            })
            .expect("read")
        });
        assert_eq!(n, data.len() as u64);
        // Every byte was read by some reader thread and lands in one merged range.
        assert_eq!(damage.zeroed_bytes, data.len() as u64);
        assert_eq!(damage.ranges.len(), 1);
    }

    #[test]
    fn reader_panic_is_error_not_hang() {
        let open = || -> io::Result<Box<dyn ReadSeek>> { Ok(Box::new(Boom)) };
        for readers in [1, 4] {
            let r = read_with(&open, 3 * SEGMENT, readers, |r| {
                let mut v = Vec::new();
                r.read_to_end(&mut v)?;
                Ok(v)
            });
            assert!(r.is_err(), "readers {readers}");
        }
    }
}
