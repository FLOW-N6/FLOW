//! Memory use of large volumes: NTFS with shadow copies (VSS, ADR 0028/0064) and HFS+.
//!
//! Both volumes are synthetic and not held in memory: a [`BlockDevice`] that computes MFT
//! entries or catalog nodes from the entry number on read. This allows measuring
//! millions of files without the image itself distorting the measurement. The
//! VSS structures follow the same public format description as the reader (see
//! `src/fs/vss.rs`); this only checks our own interpretation, not a volume written
//! by Windows.
//!
//! - `vss_enumeration_matches_reference`: enumeration via [`probe`] against an independent
//!   recomputation (each shadow copy fully opened on its own, compared in the test) and against a
//!   fixed fingerprint that was created with the state before the memory optimisation.
//! - `vss_memory_does_not_grow_with_snapshots`, `hfsplus_memory_per_file`: guards against a
//!   regression (bytes per file).
//! - `bench_*` (`--ignored`): measurement with `FLOWN6_BENCH_FILES` / `FLOWN6_BENCH_SNAPS`.

#![allow(clippy::unwrap_used)]

use flown6_image::fs::{FileSystem, Snapshots, VersionDiff, probe, probe_current};
use flown6_image::{BlockDevice, Entry};
use sha2::{Digest, Sha256};
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

// ------------------------------------------------------------ counting allocator

struct Counting;

static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn add(n: usize) {
    let c = CUR.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(c, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        add(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        add(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if n >= l.size() {
            add(n - l.size());
        } else {
            CUR.fetch_sub(l.size() - n, Ordering::Relaxed);
        }
        unsafe { System.realloc(p, l, n) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        CUR.fetch_sub(l.size(), Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// The measurements share the counter: never two at the same time.
static MEASURE: Mutex<()> = Mutex::new(());

/// Runs `f`: (result, peak above the level before, growth afterwards), in bytes.
fn measured<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    let before = CUR.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let out = f();
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    let kept = CUR.load(Ordering::Relaxed).saturating_sub(before);
    (out, peak, kept)
}

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Copies the part of `src` (located at `src_off` in the device) that falls into `buf` (from `off`).
fn overlay(off: u64, buf: &mut [u8], src_off: u64, src: &[u8]) {
    let (a, b) = (
        off.max(src_off),
        (off + buf.len() as u64).min(src_off + src.len() as u64),
    );
    if a < b {
        buf[(a - off) as usize..(b - off) as usize]
            .copy_from_slice(&src[(a - src_off) as usize..(b - src_off) as usize]);
    }
}

// ------------------------------------------------------------ NTFS with shadow copies

const REC: u64 = 1024;
const CLUSTER: u64 = 4096;
const VSS_BLOCK: u64 = 16384;
const MFT_OFF: u64 = 1 << 20;
const ROOT: u64 = 5;
const FIRST: u64 = 16;
const VSS_ID: [u8; 16] = [
    0x6B, 0x87, 0x08, 0x38, 0x76, 0xC1, 0x48, 0x4E, 0xB7, 0xAE, 0x04, 0x04, 0x6E, 0x6C, 0xC7, 0x52,
];
const T0: i64 = 1_600_000_000;

/// NTFS volume with `snaps` shadow copies. State 0 is today, state `s` the s-th newest
/// shadow copy (number in the catalog: `snaps - s + 1`). Between two states individual
/// files change (size and time), some appear or disappear, individual folders
/// are renamed.
struct NtfsVss {
    dirs: u64,
    files: u64,
    snaps: u64,
    /// Individual files carry the name and folder of their predecessor (two entries, one path).
    twins: bool,
    mft_bytes: u64,
    head: Vec<u8>,
    meta_off: u64,
    meta: Vec<u8>,
    save_off: u64,
    size: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Created at boundary `b`: missing in the states `s >= b`.
    Born(u64),
    /// Deleted at boundary `b`: allocated in the states `s >= b`, a free entry afterwards.
    Gone(u64),
    Ads,
    NonResident,
    Plain,
}

impl NtfsVss {
    fn new(files: u64, snaps: u64) -> NtfsVss {
        let dirs = (files / 12).max(8);
        let recs = (FIRST + dirs + files).div_ceil(16) * 16;
        let mft_bytes = recs * REC;
        let meta_off = (MFT_OFF + mft_bytes).div_ceil(VSS_BLOCK) * VSS_BLOCK;
        let mut v = NtfsVss {
            dirs,
            files,
            snaps,
            twins: false,
            mft_bytes,
            head: vec![0u8; VSS_BLOCK as usize],
            meta_off,
            meta: Vec::new(),
            save_off: 0,
            size: 0,
        };
        // Metadata: catalog, header and block list per store.
        let blocks = mft_bytes / VSS_BLOCK;
        let mut lists: Vec<Vec<u64>> = Vec::new();
        for s in 1..=snaps {
            lists.push((0..blocks).filter(|&b| v.block_differs(b, s)).collect());
        }
        let list_blocks = |n: usize| n.div_ceil(508).max(1) as u64;
        let meta_blocks: u64 = 1 + lists.iter().map(|l| 1 + list_blocks(l.len())).sum::<u64>();
        v.save_off = meta_off + meta_blocks * VSS_BLOCK;
        v.size = v.save_off + snaps * mft_bytes;
        let block = |rec: u32, next: u64| {
            let mut b = vec![0u8; VSS_BLOCK as usize];
            b[..16].copy_from_slice(&VSS_ID);
            b[16..20].copy_from_slice(&1u32.to_le_bytes());
            b[20..24].copy_from_slice(&rec.to_le_bytes());
            b[40..48].copy_from_slice(&next.to_le_bytes());
            b
        };
        let mut meta = block(2, 0);
        let mut pos = meta_off + VSS_BLOCK;
        for (i, list) in lists.iter().enumerate() {
            let s = i as u64 + 1;
            let header = pos;
            meta.extend(block(4, 0));
            pos += VSS_BLOCK;
            let first = pos;
            let chunks: Vec<&[u64]> = list.chunks(508).collect();
            for (k, c) in chunks.iter().enumerate() {
                let next = if k + 1 < chunks.len() {
                    pos + VSS_BLOCK
                } else {
                    0
                };
                let mut b = block(3, next);
                for (j, &blk) in c.iter().enumerate() {
                    let o = 128 + j * 32;
                    let orig = MFT_OFF + blk * VSS_BLOCK;
                    b[o..o + 8].copy_from_slice(&orig.to_le_bytes());
                    b[o + 16..o + 24].copy_from_slice(&v.saved(s, blk).to_le_bytes());
                }
                meta.extend(b);
                pos += VSS_BLOCK;
            }
            if chunks.is_empty() {
                meta.extend(block(3, 0));
                pos += VSS_BLOCK;
            }
            // Catalog: type 2 (shadow copy) and type 3 (location of the store); newest first.
            let mut guid = [0u8; 16];
            guid[..8].copy_from_slice(&s.to_le_bytes());
            let created = (T0 + 11_644_473_600 + (snaps - s) as i64 * 86_400) as u64 * 10_000_000;
            let o = 128 + i * 256;
            meta[o..o + 8].copy_from_slice(&2u64.to_le_bytes());
            meta[o + 16..o + 32].copy_from_slice(&guid);
            meta[o + 48..o + 56].copy_from_slice(&created.to_le_bytes());
            let o = o + 128;
            meta[o..o + 8].copy_from_slice(&3u64.to_le_bytes());
            meta[o + 8..o + 16].copy_from_slice(&first.to_le_bytes());
            meta[o + 16..o + 32].copy_from_slice(&guid);
            meta[o + 32..o + 40].copy_from_slice(&header.to_le_bytes());
        }
        assert!(snaps <= 60, "one catalog block");
        assert_eq!(pos, v.save_off);
        v.meta = meta;
        // Boot sector and VSS header.
        let h = &mut v.head;
        h[3..11].copy_from_slice(b"NTFS    ");
        h[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        h[0x0D] = 8;
        h[0x28..0x30].copy_from_slice(&(v.size / 512).to_le_bytes());
        h[0x30..0x38].copy_from_slice(&(MFT_OFF / CLUSTER).to_le_bytes());
        h[0x38..0x40].copy_from_slice(&(MFT_OFF / CLUSTER).to_le_bytes());
        h[0x40] = 0xF6;
        h[0x48..0x50].copy_from_slice(&0x1234_5678_9ABC_DEF0u64.to_le_bytes());
        h[510] = 0x55;
        h[511] = 0xAA;
        if snaps > 0 {
            h[0x1E00..0x1E10].copy_from_slice(&VSS_ID);
            h[0x1E10..0x1E14].copy_from_slice(&1u32.to_le_bytes());
            h[0x1E14..0x1E18].copy_from_slice(&1u32.to_le_bytes());
            h[0x1E30..0x1E38].copy_from_slice(&meta_off.to_le_bytes());
        }
        v
    }

    /// Offset at which block `blk` of the `$MFT` is saved in state `s`.
    fn saved(&self, s: u64, blk: u64) -> u64 {
        self.save_off + (s - 1) * self.mft_bytes + blk * VSS_BLOCK
    }

    fn kind(&self, f: u64) -> Kind {
        let h = mix(f ^ 0xA5A5);
        let b = 1 + (h >> 8) % self.snaps.max(1);
        match h % 100 {
            0 if self.snaps > 0 => Kind::Born(b),
            1 | 2 if self.snaps > 0 => Kind::Gone(b),
            3 => Kind::Ads,
            4 => Kind::NonResident,
            _ => Kind::Plain,
        }
    }

    /// Was file `f` changed at boundary `j` (between state `j` and `j - 1`)?
    fn modified(&self, f: u64, j: u64) -> bool {
        mix(f.wrapping_mul(31) ^ (j << 40)).is_multiple_of(150)
    }

    /// Boundary at which folder `d` was renamed (0 = never).
    fn renamed(&self, d: u64) -> u64 {
        if self.snaps > 0 && d >= 8 && d % 97 == 13 {
            1 + mix(d) % self.snaps
        } else {
            0
        }
    }

    /// Does entry `r` differ between state `s` and state `s - 1`?
    fn differs(&self, r: u64, s: u64) -> bool {
        if r < FIRST {
            return false;
        }
        if r < FIRST + self.dirs {
            return self.renamed(r - FIRST) == s;
        }
        let f = r - FIRST - self.dirs;
        if f >= self.files {
            return false;
        }
        match self.kind(f) {
            Kind::Born(b) if s > b => false,
            Kind::Born(b) | Kind::Gone(b) if s == b => true,
            _ => self.modified(f, s),
        }
    }

    fn block_differs(&self, blk: u64, s: u64) -> bool {
        (blk * 16..blk * 16 + 16).any(|r| self.differs(r, s))
    }

    /// MFT entry `r` in state `s`.
    fn record(&self, r: u64, s: u64) -> [u8; REC as usize] {
        let mut b = [0u8; REC as usize];
        let ft = |t: i64| ((t + 11_644_473_600) as u64) * 10_000_000;
        let mut w = RecWriter { b: &mut b, p: 0x38 };
        if r == 0 {
            w.std_info(ft(T0), 0x06);
            w.file_name(ROOT, 5, "$MFT", ft(T0));
            // Run list: one run from the cluster of the $MFT.
            let (len, lcn) = (self.mft_bytes / CLUSTER, MFT_OFF / CLUSTER);
            let mut runs = vec![0x24];
            runs.extend(&(len as u32).to_le_bytes());
            runs.extend(&(lcn as u16).to_le_bytes());
            runs.push(0);
            w.data_nonresident(&runs, self.mft_bytes);
            w.finish(1, 1);
        } else if r == ROOT {
            w.std_info(ft(T0), 0x06);
            w.file_name(ROOT, 5, ".", ft(T0));
            w.finish(5, 3);
        } else if r >= FIRST && r < FIRST + self.dirs {
            let d = r - FIRST;
            let (parent, pseq) = if d < 8 {
                (ROOT, 5)
            } else {
                (FIRST + (d - 8) / 8, 1)
            };
            let rn = self.renamed(d);
            let name = if rn != 0 && s >= rn {
                format!("d{d:05}-vorher")
            } else {
                format!("d{d:05}-Ordner")
            };
            w.std_info(ft(T0 + d as i64), 0x10);
            w.file_name(parent, pseq, &name, ft(T0 + d as i64));
            w.finish(1, 3);
        } else if r >= FIRST + self.dirs && r < FIRST + self.dirs + self.files {
            let f = r - FIRST - self.dirs;
            let kind = self.kind(f);
            let in_use = match kind {
                Kind::Born(at) if s >= at => return [0u8; REC as usize],
                Kind::Gone(at) => s >= at,
                _ => true,
            };
            let ver = (s + 1..=self.snaps)
                .filter(|&j| self.modified(f, j))
                .count() as u64;
            let mtime = ft(T0 + (f % 100_000) as i64 + ver as i64 * 86_400);
            // Twin: same folder and name as the file before it.
            let named = if self.twins && f % 501 == 250 {
                f - 1
            } else {
                f
            };
            let parent = FIRST + mix(named) % self.dirs;
            w.std_info(mtime, 0x20);
            w.file_name(parent, 1, &format!("f{named:07}-Dokument.bin"), mtime);
            if f.is_multiple_of(11) {
                let other = FIRST + mix(f ^ 0x77) % self.dirs;
                w.file_name(other, 1, &format!("f{f:07}-Link.bin"), mtime);
            }
            if kind == Kind::NonResident || (matches!(kind, Kind::Gone(_)) && f.is_multiple_of(2)) {
                // Two clusters in the gap before the $MFT (read as zeros).
                let runs = [0x11, 0x02, 0x10, 0x00];
                w.data_nonresident(&runs, 5000 + f % 3000 + ver);
            } else {
                let len = (8 + f % 40 + ver) as usize;
                let data: Vec<u8> = (0..len).map(|i| (f + ver * 7 + i as u64) as u8).collect();
                w.data_resident("", &data);
            }
            if kind == Kind::Ads {
                w.data_resident("Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n");
            }
            w.finish(if in_use { 1 } else { 2 }, u16::from(in_use));
        }
        b
    }
}

struct RecWriter<'a> {
    b: &'a mut [u8; REC as usize],
    p: usize,
}

impl RecWriter<'_> {
    fn resident(&mut self, ty: u32, name: &str, value: &[u8]) {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let voff = (0x18 + name.len()).div_ceil(8) * 8;
        let len = (voff + value.len()).div_ceil(8) * 8;
        let a = &mut self.b[self.p..self.p + len];
        a[..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[9] = (name.len() / 2) as u8;
        a[0x0A..0x0C].copy_from_slice(&0x18u16.to_le_bytes());
        a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[0x14..0x16].copy_from_slice(&(voff as u16).to_le_bytes());
        a[0x18..0x18 + name.len()].copy_from_slice(&name);
        a[voff..voff + value.len()].copy_from_slice(value);
        self.p += len;
    }

    fn std_info(&mut self, time: u64, attrs: u32) {
        let mut v = [0u8; 0x30];
        for i in 0..4 {
            v[i * 8..i * 8 + 8].copy_from_slice(&(time + i as u64 * 10_000_000).to_le_bytes());
        }
        v[0x20..0x24].copy_from_slice(&attrs.to_le_bytes());
        self.resident(0x10, "", &v);
    }

    fn file_name(&mut self, parent: u64, pseq: u16, name: &str, time: u64) {
        let n: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut v = vec![0u8; 0x42 + n.len()];
        v[..8].copy_from_slice(&(parent | u64::from(pseq) << 48).to_le_bytes());
        for i in 0..4 {
            v[8 + i * 8..16 + i * 8].copy_from_slice(&time.to_le_bytes());
        }
        v[0x40] = (n.len() / 2) as u8;
        v[0x41] = 1;
        v[0x42..].copy_from_slice(&n);
        self.resident(0x30, "", &v);
    }

    fn data_resident(&mut self, name: &str, data: &[u8]) {
        self.resident(0x80, name, data);
    }

    fn data_nonresident(&mut self, runs: &[u8], size: u64) {
        let len = (0x40 + runs.len()).div_ceil(8) * 8;
        let a = &mut self.b[self.p..self.p + len];
        a[..4].copy_from_slice(&0x80u32.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1;
        a[0x20..0x22].copy_from_slice(&0x40u16.to_le_bytes());
        a[0x28..0x30]
            .copy_from_slice(&size.div_ceil(CLUSTER).saturating_mul(CLUSTER).to_le_bytes());
        a[0x30..0x38].copy_from_slice(&size.to_le_bytes());
        a[0x38..0x40].copy_from_slice(&size.to_le_bytes());
        a[0x40..0x40 + runs.len()].copy_from_slice(runs);
        self.p += len;
    }

    /// Finalises the entry: end marker, header, fixups.
    fn finish(self, seq: u16, flags: u16) {
        let b = self.b;
        b[self.p..self.p + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let used = self.p + 8;
        assert!(used <= 1000);
        b[..4].copy_from_slice(b"FILE");
        b[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        b[6..8].copy_from_slice(&3u16.to_le_bytes());
        b[0x10..0x12].copy_from_slice(&seq.to_le_bytes());
        b[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        b[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        b[0x18..0x1C].copy_from_slice(&(used as u32).to_le_bytes());
        b[0x1C..0x20].copy_from_slice(&(REC as u32).to_le_bytes());
        b[0x30..0x32].copy_from_slice(&1u16.to_le_bytes());
        for (i, end) in [510usize, 1022].into_iter().enumerate() {
            let save = [b[end], b[end + 1]];
            b[0x32 + i * 2..0x34 + i * 2].copy_from_slice(&save);
            b[end..end + 2].copy_from_slice(&1u16.to_le_bytes());
        }
    }
}

impl BlockDevice for NtfsVss {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if off >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.size - off) as usize;
        let buf = &mut buf[..n];
        buf.fill(0);
        overlay(off, buf, 0, &self.head);
        overlay(off, buf, self.meta_off, &self.meta);
        // $MFT today (state 0) and the saved blocks per state.
        let end = off + n as u64;
        let mut region = |base: u64, s: u64| {
            let (a, b) = (off.max(base), end.min(base + self.mft_bytes));
            if a >= b {
                return;
            }
            for r in (a - base) / REC..(b - base).div_ceil(REC) {
                overlay(off, buf, base + r * REC, &self.record(r, s));
            }
        };
        region(MFT_OFF, 0);
        for s in 1..=self.snaps {
            region(self.save_off + (s - 1) * self.mft_bytes, s);
        }
        Ok(n)
    }
}

/// One line per entry; with `content` additionally content, allocated bytes and data offset.
fn line(fs: &dyn FileSystem, e: &Entry, content: bool) -> String {
    let mut s = format!(
        "{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        e.path,
        e.size,
        e.mtime,
        e.ctime,
        e.atime,
        e.btime,
        e.inode,
        e.deleted,
        e.attributes,
        e.stream
    );
    if content {
        let mut data = Vec::new();
        let read = fs
            .open(&e.path)
            .and_then(|mut r| Ok(r.read_to_end(&mut data)?));
        let hash: String = Sha256::digest(&data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        s.push_str(&format!(
            "|{}|{hash}|{:?}|{:?}",
            read.is_ok(),
            fs.allocated(&e.path),
            fs.data_offset(&e.path)
        ));
    }
    s
}

/// Fingerprint of the whole enumeration in its order; content for all versions from
/// shadow copies and every `every`-th other file.
fn fingerprint(fs: &dyn FileSystem, every: usize) -> String {
    let mut h = Sha256::new();
    for (i, e) in fs.entries().iter().enumerate() {
        let vss = e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-"));
        let content = (vss || i % every == 0) && !e.path.starts_with('$');
        h.update(line(fs, e, content).as_bytes());
        h.update(b"\n");
    }
    for w in fs.warnings() {
        h.update(w.as_bytes());
        h.update(b"\n");
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Independent recomputation of what [`probe`] must return for an NTFS with shadow copies
/// (ADR 0028/0064): each shadow copy fully opened, newest first; a file
/// counts if it does not exist today or differs from the next newer known state in size
/// or modification time. Returns the lines (with content) of all expected entries.
fn reference(dev: Arc<dyn BlockDevice>) -> Vec<String> {
    // Current state with journals: the volume without the VSS header.
    struct NoVss(Arc<dyn BlockDevice>);
    impl BlockDevice for NoVss {
        fn size(&self) -> u64 {
            self.0.size()
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read_at(off, buf)?;
            overlay(off, &mut buf[..n], 0x1E00, &[0u8; 512]);
            Ok(n)
        }
    }
    let cur = probe(Arc::new(NoVss(dev.clone()))).unwrap().unwrap();
    let snaps = Snapshots::read(dev).unwrap();
    let mut newer: HashMap<String, (u64, Option<i64>)> = HashMap::new();
    let mut out: Vec<(String, String)> = Vec::new();
    for info in snaps.list().iter().rev() {
        let fs = snaps.open(info.number).unwrap();
        for e in fs.entries() {
            if e.deleted.is_some()
                || (e.path.starts_with('$') && !e.path.contains('/'))
                || e.path.starts_with("System Volume Information/")
            {
                continue;
            }
            let known = newer.get(&e.path).copied().or_else(|| {
                let c = cur.entries();
                c.binary_search_by(|x| x.path.as_str().cmp(&e.path))
                    .ok()
                    .map(|i| (c[i].size, c[i].mtime))
            });
            if known == Some((e.size, e.mtime)) {
                continue;
            }
            newer.insert(e.path.clone(), (e.size, e.mtime));
            let mut d = e.clone();
            d.path = format!("[deleted]/vss-{}/{}", info.number, e.path);
            d.deleted = Some(format!("vss-{}", info.number));
            // Content from the shadow copy itself; the data offset does not apply there.
            let mut l = line(fs.as_ref(), e, true);
            l = l.replacen(
                &line(fs.as_ref(), e, false),
                &line(fs.as_ref(), &d, false),
                1,
            );
            let cut = l.rfind('|').unwrap();
            out.push((d.path, format!("{}|None", &l[..cut])));
        }
    }
    for e in cur.entries() {
        let state = e.deleted.as_deref().unwrap_or("");
        let names_only =
            matches!(state, "usn" | "i30" | "logfile") || (state == "mft" && e.size == 0);
        let orig = e.path.splitn(3, '/').nth(2).unwrap_or("");
        if names_only && newer.contains_key(orig) {
            continue;
        }
        out.push((
            e.path.clone(),
            line(cur.as_ref(), e, !e.path.starts_with('$')),
        ));
    }
    out.sort();
    out.into_iter().map(|x| x.1).collect()
}

#[test]
fn vss_enumeration_matches_reference() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    // The third case has duplicate paths (detour via the full reader) and no fingerprint.
    for (files, snaps, twins, want) in [
        (
            3000u64,
            3u64,
            false,
            "e8996039c56579050d2290f83f6fc49934a52bd63bf4f6105b8dd5d5418a9679",
        ),
        (
            700,
            6,
            false,
            "7c39db0fa328e9453688fed8a09ef9aadf9c6543a1a1bf656f439f23a7859a97",
        ),
        (3000, 3, true, ""),
    ] {
        let mut vol = NtfsVss::new(files, snaps);
        vol.twins = twins;
        let dev: Arc<dyn BlockDevice> = Arc::new(vol);
        let fs = probe(dev.clone()).unwrap().unwrap();
        assert_eq!(fs.kind(), "ntfs");
        assert!(fs.entries().windows(2).all(|w| w[0].path < w[1].path));
        let got: Vec<String> = fs
            .entries()
            .iter()
            .map(|e| line(fs.as_ref(), e, !e.path.starts_with('$')))
            .collect();
        let want_lines = reference(dev);
        assert_eq!(got.len(), want_lines.len());
        for (g, w) in got.iter().zip(&want_lines) {
            assert_eq!(g, w);
        }
        // The volume should contain all cases, otherwise the comparison would not check them.
        let count = |p: &dyn Fn(&Entry) -> bool| fs.entries().iter().filter(|e| p(e)).count();
        for n in 1..=snaps {
            let state = format!("vss-{n}");
            assert!(
                count(&|e| e.deleted.as_deref() == Some(&state)) > 0,
                "{state}"
            );
        }
        assert!(count(&|e| e.deleted.as_deref() == Some("mft")) > 0);
        assert!(files < 1000 || count(&|e| e.stream.is_some() && e.deleted.is_some()) > 0);
        assert!(count(&|e| e.path.contains("-vorher/")) > 0);
        assert!(fs.open("[deleted]/vss-1/gibt-es-nicht").is_err());
        // Fingerprint from the state before the memory optimisation (order, metadata,
        // content, notes).
        if !want.is_empty() {
            assert_eq!(
                fingerprint(fs.as_ref(), 1),
                want,
                "{files} files, {snaps} shadow copies"
            );
        }
    }
}

/// [`Snapshots::versions`] returns the same versions as the full reader with
/// [`VersionDiff::add`], and its file system opens exactly these files.
#[test]
fn snapshot_versions_match_full_reader() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    for twins in [false, true] {
        let mut vol = NtfsVss::new(2000, 4);
        vol.twins = twins;
        let dev: Arc<dyn BlockDevice> = Arc::new(vol);
        let cur = probe_current(dev.clone()).unwrap().unwrap();
        let snaps = Snapshots::read(dev).unwrap();
        let mut full = VersionDiff::new(cur.entries());
        let mut lean = VersionDiff::new(cur.entries());
        let mut total = 0;
        for info in snaps.list().iter().rev() {
            let fs = snaps.open(info.number).unwrap();
            let want = full.add(info.number, fs.entries());
            let (got, small) = snaps.versions(info.number, &mut lean).unwrap();
            assert_eq!(got, want, "Schattenkopie {}", info.number);
            assert_eq!(small.warnings(), fs.warnings());
            let prefix = format!("[deleted]/vss-{}/", info.number);
            for e in &got {
                let orig = e.path.strip_prefix(&prefix).unwrap();
                let read = |f: &dyn FileSystem| {
                    let mut v = Vec::new();
                    f.open(orig).unwrap().read_to_end(&mut v).unwrap();
                    v
                };
                assert_eq!(read(small.as_ref()), read(fs.as_ref()), "{orig}");
                assert_eq!(small.allocated(orig), fs.allocated(orig));
            }
            total += got.len();
        }
        assert!(total > 100);
        assert_eq!(lean.into_paths(), full.into_paths());
        assert!(
            snaps
                .versions(99, &mut VersionDiff::new(cur.entries()))
                .is_err()
        );
    }
}

/// The memory of a volume with shadow copies depends on the number of its files and of the
/// changed versions, not on the number of shadow copies.
#[test]
fn vss_memory_does_not_grow_with_snapshots() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    let files = 20_000u64;
    let run = |snaps: u64| {
        let dev: Arc<dyn BlockDevice> = Arc::new(NtfsVss::new(files, snaps));
        let (fs, peak, kept) = measured(|| probe(dev).unwrap().unwrap());
        let versions = fs
            .entries()
            .iter()
            .filter(|e| e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-")))
            .count();
        (peak as u64 / files, kept as u64 / files, versions)
    };
    let (peak0, kept0, _) = run(0);
    let (peak8, kept8, versions) = run(8);
    eprintln!(
        "without: peak {peak0} B/file, retained {kept0}; 8 shadow copies: {peak8}, {kept8} ({versions} versions)"
    );
    assert!(versions > 500);
    assert!(
        peak8 <= peak0 + LIMIT_VSS_PEAK_EXTRA,
        "peak {peak8} vs. {peak0} B/file"
    );
    assert!(
        kept8 <= kept0 + LIMIT_VSS_KEPT_EXTRA,
        "retained {kept8} vs. {kept0} B/file"
    );
    assert!(
        peak8 <= LIMIT_VSS_PEAK && kept8 <= LIMIT_VSS_KEPT,
        "{peak8} / {kept8} B/file"
    );
}

/// Permitted extra memory per file of the current state with eight shadow copies.
const LIMIT_VSS_PEAK_EXTRA: u64 = 100;
const LIMIT_VSS_KEPT_EXTRA: u64 = 150;
/// Upper limits per file with eight shadow copies (measured 763 and 400; before the change
/// 5623 and 5003). Since case schema 12 (milliseconds and NTFS `$FILE_NAME` times per file,
/// ADR 0088 addendum) about 914 and 486 in a debug build (793 and 430 before).
const LIMIT_VSS_PEAK: u64 = 950;
const LIMIT_VSS_KEPT: u64 = 500;

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
#[ignore = "measurement: cargo test -p flown6-image --release --test fs_memory -- --ignored --nocapture bench_vss"]
fn bench_vss() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    let files = env("FLOWN6_BENCH_FILES", 500_000);
    let snaps = env("FLOWN6_BENCH_SNAPS", 4);
    let dev = Arc::new(NtfsVss::new(files, snaps));
    let plain: Arc<dyn BlockDevice> = Arc::new(NtfsVss::new(files, 0));
    let t = Instant::now();
    let (fs0, peak0, kept0) = measured(|| probe(plain).unwrap().unwrap());
    let t0 = t.elapsed();
    let n0 = fs0.entries().len();
    drop(fs0);
    let t = Instant::now();
    let (fs, peak, kept) = measured(|| probe(dev).unwrap().unwrap());
    let t1 = t.elapsed();
    let versions = fs
        .entries()
        .iter()
        .filter(|e| e.deleted.as_deref().is_some_and(|s| s.starts_with("vss-")))
        .count();
    let per = |b: usize| b as f64 / files as f64;
    println!(
        "NTFS {files} files, {n0} entries without shadow copies: peak {:.0} B/file, retained {:.0} B/file, {:.2?}",
        per(peak0),
        per(kept0),
        t0
    );
    println!(
        "with {snaps} shadow copies ({versions} versions, {} entries): peak {:.0} B/file ({} MiB), retained {:.0} B/file ({} MiB), {:.2?}",
        fs.entries().len(),
        per(peak),
        peak >> 20,
        per(kept),
        kept >> 20,
        t1
    );
    println!(
        "per shadow copy: peak {:.0} B/file, retained {:.0} B/file",
        (per(peak) - per(peak0)) / snaps as f64,
        (per(kept) - per(kept0)) / snaps as f64
    );
    println!("Fingerabdruck {}", fingerprint(fs.as_ref(), 997));
}

// ------------------------------------------------------------ HFS+

const HFS_BLOCK: u64 = 4096;
const NODE: u64 = 8192;
/// Records per leaf node.
const PER_LEAF: u64 = 24;
const EXT_BLOCK: u64 = 16;
const CAT_BLOCK: u64 = 32;
/// Bits per map node.
const MAP_BITS: u64 = (NODE - 14 - 4) * 8;

/// HFS+ volume with `items` catalog entries: every 16th is a folder (tree with fan-out 6),
/// the other files in the folder before it.
struct Hfs {
    items: u64,
    map_nodes: u64,
    leaves: u64,
    data_block: u64,
    total_blocks: u64,
}

impl Hfs {
    fn new(items: u64) -> Hfs {
        let leaves = items.div_ceil(PER_LEAF);
        // The header node covers (NODE - 256) * 8 bits, the rest is in map nodes.
        let mut map_nodes = 0;
        while (NODE - 256) * 8 + map_nodes * MAP_BITS < 1 + map_nodes + leaves {
            map_nodes += 1;
        }
        let nodes = 1 + map_nodes + leaves;
        let data_block = CAT_BLOCK + nodes * NODE / HFS_BLOCK;
        Hfs {
            items,
            map_nodes,
            leaves,
            data_block,
            total_blocks: data_block + 4096,
        }
    }

    fn nodes(&self) -> u64 {
        1 + self.map_nodes + self.leaves
    }

    fn header(&self) -> Vec<u8> {
        let mut v = vec![0u8; 512];
        v[..2].copy_from_slice(b"H+");
        v[2..4].copy_from_slice(&4u16.to_be_bytes());
        v[40..44].copy_from_slice(&(HFS_BLOCK as u32).to_be_bytes());
        v[44..48].copy_from_slice(&(self.total_blocks as u32).to_be_bytes());
        let mut fork = |at: usize, size: u64, start: u64| {
            let blocks = size.div_ceil(HFS_BLOCK) as u32;
            v[at..at + 8].copy_from_slice(&size.to_be_bytes());
            v[at + 12..at + 16].copy_from_slice(&blocks.to_be_bytes());
            v[at + 16..at + 20].copy_from_slice(&(start as u32).to_be_bytes());
            v[at + 20..at + 24].copy_from_slice(&blocks.to_be_bytes());
        };
        fork(192, HFS_BLOCK, EXT_BLOCK);
        fork(272, self.nodes() * NODE, CAT_BLOCK);
        v
    }

    /// Header node of a B-tree with `total` nodes of size `ns`.
    fn tree_header(ns: usize, total: u32, first_leaf: u32, last_leaf: u32, flink: u32) -> Vec<u8> {
        let mut n = vec![0u8; ns];
        n[..4].copy_from_slice(&flink.to_be_bytes());
        n[8] = 1;
        n[10..12].copy_from_slice(&3u16.to_be_bytes());
        let h = 14;
        n[h + 2..h + 6].copy_from_slice(&first_leaf.to_be_bytes());
        n[h + 10..h + 14].copy_from_slice(&first_leaf.to_be_bytes());
        n[h + 14..h + 18].copy_from_slice(&last_leaf.to_be_bytes());
        n[h + 18..h + 20].copy_from_slice(&(ns as u16).to_be_bytes());
        n[h + 22..h + 26].copy_from_slice(&total.to_be_bytes());
        n[248..ns - 8].fill(0xFF);
        for (i, off) in [14u16, 120, 248, ns as u16 - 8].into_iter().enumerate() {
            n[ns - 2 * (i + 1)..ns - 2 * i].copy_from_slice(&off.to_be_bytes());
        }
        n
    }

    fn node(&self, n: u64) -> Vec<u8> {
        let ns = NODE as usize;
        let first_leaf = 1 + self.map_nodes;
        if n == 0 {
            let flink = u32::from(self.map_nodes > 0);
            return Hfs::tree_header(
                ns,
                self.nodes() as u32,
                first_leaf as u32,
                (self.nodes() - 1) as u32,
                flink,
            );
        }
        let mut b = vec![0u8; ns];
        if n < first_leaf {
            let next = if n + 1 < first_leaf { n + 1 } else { 0 };
            b[..4].copy_from_slice(&(next as u32).to_be_bytes());
            b[8] = 2;
            b[10..12].copy_from_slice(&1u16.to_be_bytes());
            b[14..ns - 4].fill(0xFF);
            b[ns - 2..].copy_from_slice(&14u16.to_be_bytes());
            b[ns - 4..ns - 2].copy_from_slice(&(ns as u16 - 4).to_be_bytes());
            return b;
        }
        let leaf = n - first_leaf;
        let next = if n + 1 < self.nodes() { n + 1 } else { 0 };
        b[..4].copy_from_slice(&(next as u32).to_be_bytes());
        b[8] = 0xFF;
        b[9] = 1;
        let lo = leaf * PER_LEAF;
        let hi = (lo + PER_LEAF).min(self.items);
        b[10..12].copy_from_slice(&((hi - lo) as u16).to_be_bytes());
        let mut p = 14usize;
        for (k, i) in (lo..hi).enumerate() {
            b[ns - 2 * (k + 1)..ns - 2 * k].copy_from_slice(&(p as u16).to_be_bytes());
            p = self.item(i, &mut b, p);
        }
        let k = (hi - lo) as usize;
        b[ns - 2 * (k + 1)..ns - 2 * k].copy_from_slice(&(p as u16).to_be_bytes());
        b
    }

    /// Writes the catalog record of entry `i` at `p`; returns the end.
    fn item(&self, i: u64, b: &mut [u8], p: usize) -> usize {
        let id = (16 + i) as u32;
        let folder = i.is_multiple_of(16);
        let (parent, name) = if folder {
            let q = i / 16;
            let parent = if q == 0 { 2 } else { 16 + ((q - 1) / 6) * 16 };
            (parent as u32, format!("Ordner{q:06}"))
        } else {
            ((16 + i - i % 16) as u32, format!("Datei_{i:08}.jpg"))
        };
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let key_len = 6 + name.len();
        b[p..p + 2].copy_from_slice(&(key_len as u16).to_be_bytes());
        b[p + 2..p + 6].copy_from_slice(&parent.to_be_bytes());
        b[p + 6..p + 8].copy_from_slice(&((name.len() / 2) as u16).to_be_bytes());
        b[p + 8..p + 8 + name.len()].copy_from_slice(&name);
        let d = p + 2 + key_len;
        let time = 3_600_000_000u32 + (i % 1_000_000) as u32;
        let rec = &mut b[d..];
        rec[..2].copy_from_slice(&(if folder { 1u16 } else { 2 }).to_be_bytes());
        rec[8..12].copy_from_slice(&id.to_be_bytes());
        for t in 0..4 {
            rec[12 + t * 4..16 + t * 4].copy_from_slice(&(time + t as u32).to_be_bytes());
        }
        if folder {
            return d + 88;
        }
        rec[42..44].copy_from_slice(&0x81A4u16.to_be_bytes());
        let mut fork = |at: usize, size: u64, start: u64| {
            let blocks = size.div_ceil(HFS_BLOCK) as u32;
            rec[at..at + 8].copy_from_slice(&size.to_be_bytes());
            rec[at + 12..at + 16].copy_from_slice(&blocks.to_be_bytes());
            rec[at + 16..at + 20].copy_from_slice(&(start as u32).to_be_bytes());
            rec[at + 20..at + 24].copy_from_slice(&blocks.to_be_bytes());
        };
        fork(88, 1000 + i % 5000, self.data_block + (i % 1000) * 2);
        if i % 50 == 7 {
            fork(168, 300, self.data_block + 2000 + i % 100);
        }
        d + 248
    }
}

impl BlockDevice for Hfs {
    fn size(&self) -> u64 {
        self.total_blocks * HFS_BLOCK
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if off >= self.size() || buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.size() - off) as usize;
        let buf = &mut buf[..n];
        // File content: fill byte per block.
        for (i, x) in buf.iter_mut().enumerate() {
            *x = ((off + i as u64) / HFS_BLOCK) as u8;
        }
        let end = off + n as u64;
        if off < CAT_BLOCK * HFS_BLOCK {
            let mut low = vec![0u8; (CAT_BLOCK * HFS_BLOCK) as usize];
            low[1024..1536].copy_from_slice(&self.header());
            let ext = Hfs::tree_header(HFS_BLOCK as usize, 1, 0, 0, 0);
            low[(EXT_BLOCK * HFS_BLOCK) as usize..][..ext.len()].copy_from_slice(&ext);
            overlay(off, buf, 0, &low);
        }
        let base = CAT_BLOCK * HFS_BLOCK;
        let (a, b) = (off.max(base), end.min(base + self.nodes() * NODE));
        if a < b {
            for node in (a - base) / NODE..(b - base).div_ceil(NODE) {
                overlay(off, buf, base + node * NODE, &self.node(node));
            }
        }
        Ok(n)
    }
}

#[test]
fn hfsplus_enumeration_keeps_its_fingerprint() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    let dev: Arc<dyn BlockDevice> = Arc::new(Hfs::new(5000));
    let fs = probe(dev).unwrap().unwrap();
    assert_eq!(fs.kind(), "hfsplus");
    assert_eq!(fs.warnings(), Vec::<String>::new());
    let e = fs.entries();
    assert!(e.windows(2).all(|w| w[0].path < w[1].path));
    let files = 5000 - 5000u64.div_ceil(16);
    let rsrc = (0..5000).filter(|i| i % 50 == 7 && i % 16 != 0).count();
    assert_eq!(e.len(), files as usize + rsrc);
    assert!(e.iter().any(|x| x.path.ends_with(":rsrc")));
    assert!(e.iter().any(|x| x.path.matches('/').count() >= 3));
    // Fingerprint from the state before the memory optimisation.
    assert_eq!(
        fingerprint(fs.as_ref(), 1),
        "4f7b3c539b3b562fe0c91ae5ff7c0d5405aa1475e0a557b4a19a0739d6c19149"
    );
}

/// Permitted bytes per entry when opening an HFS+ volume (peak, retained); measured 674
/// and 404, before the change 1137 and 655.
const LIMIT_HFS_PEAK: u64 = 850;
const LIMIT_HFS_KEPT: u64 = 520;

#[test]
fn hfsplus_memory_per_file() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    let items = 40_000u64;
    let dev: Arc<dyn BlockDevice> = Arc::new(Hfs::new(items));
    let (fs, peak, kept) = measured(|| probe(dev).unwrap().unwrap());
    let n = fs.entries().len() as u64;
    eprintln!(
        "HFS+ {n} entries: peak {} B/entry, retained {} B/entry",
        peak as u64 / n,
        kept as u64 / n
    );
    assert!(peak as u64 / n <= LIMIT_HFS_PEAK);
    assert!(kept as u64 / n <= LIMIT_HFS_KEPT);
}

#[test]
#[ignore = "measurement: cargo test -p flown6-image --release --test fs_memory -- --ignored --nocapture bench_hfsplus"]
fn bench_hfsplus() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    let items = env("FLOWN6_BENCH_FILES", 500_000);
    let dev: Arc<dyn BlockDevice> = Arc::new(Hfs::new(items));
    let t = Instant::now();
    let (fs, peak, kept) = measured(|| probe(dev).unwrap().unwrap());
    let n = fs.entries().len();
    println!(
        "HFS+ {n} entries: peak {:.0} B/entry ({} MiB), retained {:.0} B/entry ({} MiB), {:.2?}",
        peak as f64 / n as f64,
        peak >> 20,
        kept as f64 / n as f64,
        kept >> 20,
        t.elapsed()
    );
    println!("Fingerabdruck {}", fingerprint(fs.as_ref(), 997));
}

/// The current state alone (without shadow copies and journals) stays reachable via `probe_current`
/// and equals the volume without the VSS header.
#[test]
fn probe_current_ignores_snapshots() {
    let _g = MEASURE.lock().unwrap_or_else(|e| e.into_inner());
    let with: Arc<dyn BlockDevice> = Arc::new(NtfsVss::new(500, 2));
    let without: Arc<dyn BlockDevice> = Arc::new(NtfsVss::new(500, 0));
    let a = probe_current(with).unwrap().unwrap();
    let b = probe_current(without).unwrap().unwrap();
    assert!(!a.entries().is_empty());
    assert!(
        a.entries()
            .iter()
            .all(|e| !e.deleted.as_deref().is_some_and(|s| s.starts_with("vss")))
    );
    // With shadow copies there are deleted and later created files; without them there are none.
    assert!(a.entries().len() > b.entries().len() - 50);
}
