//! File carving in unallocated space (ADR 0028): searches the boundaries of allocation units
//! for file headers and determines the length from the structure of the format, not from the
//! file system. It finds files whose directory entry no longer exists –
//! without name, path and times, and only as far as they were stored contiguously.
//!
//! Two levels ([`CarveOptions::fragments`]):
//!
//! - **complete** (state `carved`): header found and the end follows from the structure – e.g.
//!   JPEG with a valid segment sequence up to EOI, PNG with valid chunk checksums up to IEND, PDF with
//!   `%%EOF` whose `startxref` points to a cross-reference table, ZIP with an end-of-central-
//!   directory whose offsets add up. Such files can be opened completely with some
//!   probability.
//! - **fragments** (state `carved-fragment`, only on request): header found, but the end is missing
//!   or the structure breaks off (overwritten, fragmented, truncated at the end of the free
//!   area). The start up to the break point is returned, at most up to the next
//!   file header or the first empty block; without a recognisable break point up to [`FRAGMENT_CAP`].
//!
//! Pieces without their own header (middle parts, ends) are not searched: without a header neither
//! the type is certain nor can a viewer display them.
//!
//! Path of a carved file: `[deleted]/<state>/<ext>/f<offset>-<length>.<ext>`, offset
//! and length decimal in bytes relative to the device of the file system. The path alone suffices to
//! open it ([`parse_path`]); whoever later opens an image without carving can still read the files of
//! an earlier run.
//!
//! Formats: JPEG, PNG, GIF, BMP, TIFF (also TIFF-based raw formats), WebP/AVI/WAV (RIFF),
//! HEIC/AVIF/MP4/MOV/M4A/3GP (ISO BMFF), Matroska/WebM, PDF, ZIP including office formats (docx,
//! xlsx, pptx, odt, ods, odp, epub, apk, jar), OLE2 (doc, xls, ppt, msg), 7z, RAR 4/5, RTF,
//! SQLite, OneNote sections and tables of contents (`.one`, `.onetoc2`), Windows event logs (EVTX), registry hives (`regf`) and headers of virtual disks
//! (VDI, VMDK, VHDX, QCOW2, VHD; [`DiskHeader`], ADR 0038). Sources: the
//! public specifications of the formats (ITU T.81, PNG/ISO 15948, GIF89a, TIFF 6.0,
//! ISO 14496-12, CIPA DC-007 (MPF), RFC 8794/9559 (EBML, Matroska), ISO 32000, APPNOTE.TXT,
//! MS-CFB, 7zFormat.txt, RAR format descriptions, sqlite.org "Database File Format", MS-ONESTORE, the
//! format descriptions of EVTX and REGF). Deliberately not included: gzip and MP3 – their end
//! does not reliably follow from the structure.
//!
//! "Complete" means more than header and end: the checks in the submodules require
//! what a decoder needs (JPEG: tables before their use; PNG: valid IHDR, IDAT with
//! zlib header; MP4: `moov` with `mvhd`; PDF: at least one object). There is deliberately
//! no decoder here.
//!
//! Small stuff ([`CarveOptions::min_pixels`]): images whose dimensions according to the header
//! give fewer pixels (default 64 × 64) are discarded and counted in [`CarveSummary::filtered_small`].
//!
//! JPEG with attachments: further images that the main image names via MPF (APP2 `MPF\0`), and an
//! appended MP4 of a motion photo (XMP `MotionPhoto`/`MicroVideo`) belong to the file if
//! they lie directly after the EOI and their structure is valid.

use crate::fs::FreeSpace;
use crate::{BlockDevice, Entry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// State of complete carved files.
pub const STATE: &str = "carved";
/// State of fragments.
pub const STATE_FRAGMENT: &str = "carved-fragment";
/// Upper limit for fragments without a recognisable end.
pub const FRAGMENT_CAP: u64 = 16 << 20;
/// Smaller finds are discarded.
const MIN_LEN: u64 = 64;
/// Work package of a thread.
const SEGMENT: u64 = 64 << 20;
/// Read size when searching for headers.
const CHUNK: usize = 1 << 20;
/// Bytes that [`sniff`] needs from the block start.
const HEAD: usize = 32;

mod archive;
mod container;
mod document;
mod image;
mod marks;
mod media;
mod vm;
mod windows;

pub use vm::DiskHeader;

use marks::{MarkView, Marks};

/// Default for [`CarveOptions::min_pixels`]: 64 × 64.
pub const MIN_PIXELS: u32 = 64 * 64;

fn default_min_pixels() -> Option<u32> {
    Some(MIN_PIXELS)
}

/// Carving settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarveOptions {
    /// Also return incomplete files (header present, end missing or structure breaks off).
    /// Without this option only files whose end follows from the structure.
    #[serde(default)]
    pub fragments: bool,
    /// Threads; 0 = automatic (cores, at most 8).
    #[serde(default, skip_serializing)]
    pub threads: usize,
    /// Images with fewer pixels (width × height according to the header) are discarded: icons,
    /// tracking pixels, thumbnails. Default [`MIN_PIXELS`]; `None` or 0 turns the filter off.
    /// Images whose dimensions cannot be read cheaply from the header are kept.
    #[serde(default = "default_min_pixels")]
    pub min_pixels: Option<u32>,
}

impl Default for CarveOptions {
    fn default() -> Self {
        CarveOptions {
            fragments: false,
            threads: 0,
            min_pixels: default_min_pixels(),
        }
    }
}

/// A find: range on the device, extension and whether the end follows from the structure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carved {
    pub offset: u64,
    pub len: u64,
    pub ext: &'static str,
    pub complete: bool,
}

impl Carved {
    /// Path in the file system (without partition prefix), see module docs.
    pub fn entry(&self) -> Entry {
        let state = if self.complete { STATE } else { STATE_FRAGMENT };
        let name = format!(
            "{ext}/f{off:014}-{len}.{ext}",
            ext = self.ext,
            off = self.offset,
            len = self.len
        );
        Entry::deleted(state, &name, self.len)
    }
}

/// Summary for the run report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CarveSummary {
    /// Were fragments requested?
    pub fragments: bool,
    /// Searched bytes (unallocated space and areas without a file system).
    pub scanned_bytes: u64,
    /// Complete files.
    pub files: u64,
    /// Fragments.
    pub fragment_files: u64,
    /// Finds per extension (complete and fragments together).
    pub by_type: BTreeMap<String, u64>,
    /// File systems without allocation information that were therefore not searched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// Images discarded because of [`CarveOptions::min_pixels`].
    #[serde(default)]
    pub filtered_small: u64,
    /// Headers of virtual disks in unallocated space (ADR 0038).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disk_headers: Vec<DiskHeader>,
}

impl CarveSummary {
    /// Takes in the finds of a [`carve_counted`] call.
    pub fn add(&mut self, found: &[Carved], scanned: u64, filtered_small: u64) {
        self.filtered_small += filtered_small;
        self.scanned_bytes += scanned;
        for c in found {
            if c.complete {
                self.files += 1;
            } else {
                self.fragment_files += 1;
            }
            *self.by_type.entry(c.ext.to_string()).or_default() += 1;
        }
    }
}

/// Offset and length from the path of a carved file (`…/[deleted]/carved…/…/f<off>-<len>.<ext>`).
/// `None` if the path does not denote a carved file.
pub fn parse_path(path: &str) -> Option<(u64, u64)> {
    let mut seg = path.split('/');
    if seg.next() != Some(crate::DELETED_DIR) || !matches!(seg.next(), Some(STATE | STATE_FRAGMENT))
    {
        return None;
    }
    let name = seg.next_back()?;
    let stem = name.strip_prefix('f')?.rsplit_once('.')?.0;
    let (off, len) = stem.split_once('-')?;
    let ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !ok(off) || !ok(len) {
        return None;
    }
    Some((off.parse().ok()?, len.parse().ok()?))
}

/// Searches the unallocated ranges `free` of `dev`. `skip` are offsets at which a file
/// recovered via the metadata already starts (no second find of the same file).
/// `progress(done, total)` is called about once per second. The result is sorted by
/// offset and independent of the number of threads.
pub fn carve(
    dev: &dyn BlockDevice,
    free: &FreeSpace,
    opts: &CarveOptions,
    skip: &[u64],
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64, u64),
) -> Vec<Carved> {
    carve_counted(dev, free, opts, skip, cancel, progress).0
}

/// Like [`carve`], plus the number of images discarded because of [`CarveOptions::min_pixels`].
pub fn carve_counted(
    dev: &dyn BlockDevice,
    free: &FreeSpace,
    opts: &CarveOptions,
    skip: &[u64],
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64, u64),
) -> (Vec<Carved>, u64) {
    let r = carve_full(dev, free, opts, skip, cancel, progress);
    (r.found, r.filtered_small)
}

/// Result of [`carve_full`].
pub struct CarveRun {
    pub found: Vec<Carved>,
    /// Images discarded because of [`CarveOptions::min_pixels`].
    pub filtered_small: u64,
    /// Headers of virtual disks, by offset (ADR 0038), independent of fragment mode.
    pub disks: Vec<DiskHeader>,
}

/// Like [`carve_counted`], plus the headers of virtual disks found.
pub fn carve_full(
    dev: &dyn BlockDevice,
    free: &FreeSpace,
    opts: &CarveOptions,
    skip: &[u64],
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64, u64),
) -> CarveRun {
    carve_packages(dev, free, opts, skip, cancel, progress, SEGMENT)
}

/// Finds and virtual disk headers of one work package.
type PackageOut = (Vec<Hit>, Vec<DiskHeader>);

/// [`carve_full`] with work packages of `segment` bytes (tests vary it; the result must not
/// depend on it).
///
/// The result is that of one sequential scan per free range: unit by unit, and after a complete
/// file the scan continues behind its end. The packages are scanned in parallel, each one
/// without knowing the files of the packages before it; the merge afterwards reconciles them
/// with the sequential scan (see [`reconcile`]).
fn carve_packages(
    dev: &dyn BlockDevice,
    free: &FreeSpace,
    opts: &CarveOptions,
    skip: &[u64],
    cancel: Option<&AtomicBool>,
    progress: &mut dyn FnMut(u64, u64),
    segment: u64,
) -> CarveRun {
    let block = u64::from(free.block.max(1));
    // Work packages: (range start, range end, package start, package end).
    let mut segs: Vec<(u64, u64, u64, u64)> = Vec::new();
    let step = (segment / block).max(1) * block;
    for &(start, len) in &free.ranges {
        let end = start.saturating_add(len).min(dev.size());
        let mut s = start;
        while s < end {
            let e = s.saturating_add(step).min(end);
            segs.push((start, end, s, e));
            s = e;
        }
    }
    let total: u64 = segs.iter().map(|s| s.3 - s.2).sum();
    let threads = match opts.threads {
        0 => std::thread::available_parallelism().map_or(2, |n| n.get().min(8)),
        n => n,
    }
    .min(segs.len().max(1));
    let next = AtomicUsize::new(0);
    let done = AtomicU64::new(0);
    // Other threads are at most a few segments behind the one that asks.
    let marks = Marks::new((threads as u64 + 1).saturating_mul(step).saturating_mul(2));
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let scanner = || Scanner {
        dev,
        block,
        fragments: opts.fragments,
        min_pixels: u64::from(opts.min_pixels.unwrap_or(0)),
        marks: MarkView::new(&marks),
        disks: Vec::new(),
    };
    let mut outs: Vec<Option<PackageOut>> = (0..segs.len()).map(|_| None).collect();
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<Vec<(usize, PackageOut)>>();
        for _ in 0..threads {
            let tx = tx.clone();
            let (segs, next, done, cancelled, scanner) =
                (&segs, &next, &done, &cancelled, &scanner);
            scope.spawn(move || {
                let mut res = Vec::new();
                let mut scan = scanner();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&seg) = segs.get(i) else { break };
                    if cancelled() {
                        break;
                    }
                    let mut out = Vec::new();
                    scan.segment(seg, &mut out, done, cancelled);
                    res.push((i, (out, std::mem::take(&mut scan.disks))));
                }
                let _ = tx.send(res);
            });
        }
        drop(tx);
        let mut pending = threads;
        while pending > 0 {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(v) => {
                    for (i, out) in v {
                        outs[i] = Some(out);
                    }
                    pending -= 1;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    progress(done.load(Ordering::Relaxed).min(total), total);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    let (mut found, mut disks) = reconcile(&segs, outs, block, &mut scanner(), &cancelled);
    progress(total, total);
    // A file recovered via the metadata already starts here; it still covers what lies in it.
    found.retain(|h| skip.binary_search(&h.c.offset).is_err());
    let small = found.iter().filter(|h| h.small).count() as u64;
    let found = found
        .into_iter()
        .filter(|h| !h.small)
        .map(|h| h.c)
        .collect();
    disks.sort_by_key(|d| d.offset);
    disks.dedup_by_key(|d| d.offset);
    CarveRun {
        found,
        filtered_small: small,
        disks,
    }
}

/// Merges the packages in order into the result of a sequential scan. A package only differs
/// from it if a complete file of an earlier package reaches into it (`cover`): the sequential
/// scan starts there only at the first unit behind that file. Finds of the package before that
/// unit belong to the file and are dropped. If one of them was complete and reaches beyond the
/// unit, the package skipped units the sequential scan reads (a file C behind the end of A but
/// inside B, which itself lies in A); then the rest of the package is scanned again from that
/// unit. Finds inside a complete file belong to it (embedded images etc.) – even if it is itself
/// discarded as too small.
fn reconcile(
    segs: &[(u64, u64, u64, u64)],
    outs: Vec<Option<PackageOut>>,
    block: u64,
    scan: &mut Scanner<'_>,
    cancelled: &dyn Fn() -> bool,
) -> (Vec<Hit>, Vec<DiskHeader>) {
    let (mut found, mut disks) = (Vec::new(), Vec::new());
    // End of the last complete file of the sequential scan (ranges ascend and do not overlap).
    let mut cover = 0u64;
    for (&seg, out) in segs.iter().zip(outs) {
        // Not scanned (cancelled).
        let Some((mut hits, mut heads)) = out else {
            continue;
        };
        let (r_start, _, s_start, s_end) = seg;
        if cover > s_start {
            let from = (r_start + (cover - r_start).div_ceil(block) * block).min(s_end);
            let reach = hits
                .iter()
                .filter(|h| h.c.complete && h.c.offset < from)
                .map(|h| h.c.offset + h.c.len)
                .max()
                .unwrap_or(0);
            if reach > from && !cancelled() {
                let mut again = Vec::new();
                scan.segment(
                    (seg.0, seg.1, from, s_end),
                    &mut again,
                    &AtomicU64::new(0),
                    cancelled,
                );
                (hits, heads) = (again, std::mem::take(&mut scan.disks));
            } else {
                hits.retain(|h| h.c.offset >= from);
                heads.retain(|d| d.offset >= from);
            }
        }
        for h in hits {
            if h.c.complete {
                cover = cover.max(h.c.offset + h.c.len);
            }
            found.push(h);
        }
        disks.extend(heads);
    }
    (found, disks)
}

/// Find of a thread; `small`: discarded because of [`CarveOptions::min_pixels`].
struct Hit {
    c: Carved,
    small: bool,
}

struct Scanner<'a> {
    dev: &'a dyn BlockDevice,
    block: u64,
    fragments: bool,
    /// Minimum number of pixels for images, 0 = no filter.
    min_pixels: u64,
    /// End markers of ZIP and PDF, shared by all threads.
    marks: MarkView<'a>,
    /// Headers of virtual disks found (also without fragment mode).
    disks: Vec<DiskHeader>,
}

impl Scanner<'_> {
    fn segment(
        &mut self,
        (r_start, r_end, s_start, s_end): (u64, u64, u64, u64),
        out: &mut Vec<Hit>,
        done: &AtomicU64,
        cancelled: &dyn Fn() -> bool,
    ) {
        let block = self.block;
        let per_chunk = (CHUNK as u64 / block).max(1);
        // Large units: only read the header of each unit instead of everything.
        let heads_only = block > CHUNK as u64;
        let mut buf = vec![0u8; if heads_only { HEAD } else { CHUNK }];
        let mut pos = s_start;
        while pos < s_end {
            if cancelled() {
                return;
            }
            let span = (per_chunk * block).min(s_end - pos);
            let want = if heads_only {
                HEAD.min(span as usize)
            } else {
                span as usize
            };
            let got = read_full(self.dev, pos, &mut buf[..want]);
            let mut skip_to = pos;
            let mut k = 0u64;
            while k * block < span {
                let at = pos + k * block;
                k += 1;
                if at < skip_to {
                    continue;
                }
                let rel = (at - pos) as usize;
                let Some(head) = buf.get(rel..got.min(rel + HEAD)).filter(|h| h.len() >= 16) else {
                    continue;
                };
                let Some(kind) = sniff(head) else { continue };
                if let Some(h) = self.measure(kind, at, r_end - at) {
                    if h.c.complete {
                        skip_to = at + h.c.len;
                    }
                    out.push(h);
                }
            }
            done.fetch_add(span, Ordering::Relaxed);
            pos += span;
            if skip_to > pos {
                // After a complete file continue at the next unit.
                let next = r_start + (skip_to - r_start).div_ceil(block) * block;
                let next = next.min(s_end);
                done.fetch_add(next - pos, Ordering::Relaxed);
                pos = next;
            }
        }
    }

    /// Checks the structure from `at`; `limit` bytes are available up to the end of the free area.
    fn measure(&mut self, kind: Kind, at: u64, limit: u64) -> Option<Hit> {
        let mut s = Src::new(self.dev, at, limit);
        let (outcome, ext) = match kind {
            Kind::Jpeg => (image::jpeg(&mut s), "jpg"),
            Kind::Png => (image::png(&mut s), "png"),
            Kind::Gif => (image::gif(&mut s), "gif"),
            Kind::Bmp => (image::bmp(&mut s), "bmp"),
            Kind::Riff => media::riff(&mut s),
            Kind::Bmff => media::bmff(&mut s),
            Kind::Tiff => image::tiff(&mut s),
            Kind::Matroska => media::matroska(&mut s),
            Kind::Pdf => (document::pdf(&mut s, self.block, &mut self.marks), "pdf"),
            Kind::Zip => container::zip(&mut s, &mut self.marks),
            Kind::Ole => container::ole(&mut s),
            Kind::SevenZ => (archive::sevenz(&mut s), "7z"),
            Kind::Rar => (archive::rar(&mut s), "rar"),
            Kind::Rtf => (document::rtf(&mut s), "rtf"),
            Kind::Sqlite => (document::sqlite(&mut s), "db"),
            Kind::OneNote => document::onenote(&mut s),
            Kind::Evtx => (windows::evtx(&mut s), "evtx"),
            Kind::Regf => (windows::regf(&mut s), "hive"),
            Kind::VmDisk => match vm::probe(&mut s) {
                Some((mut h, outcome, ext)) => {
                    h.offset = at;
                    self.disks.push(h);
                    (outcome, ext)
                }
                None => (Outcome::No, "vdi"),
            },
        };
        let (len, complete) = match outcome {
            Outcome::Complete(n) if n <= limit => (n, true),
            Outcome::Complete(_) | Outcome::No => return None,
            _ if !self.fragments => return None,
            Outcome::Checked(n) => (n, false),
            Outcome::Hard(n) => {
                let hard = n.div_ceil(self.block) * self.block;
                (self.fragment_end(&mut s, limit.min(hard)), false)
            }
            Outcome::Open => (
                self.fragment_end(&mut s, limit.min(FRAGMENT_CAP.max(self.block))),
                false,
            ),
        };
        let len = len.min(limit);
        let small = self.min_pixels > 0
            && s.dims
                .is_some_and(|(w, h)| w.saturating_mul(h) < self.min_pixels);
        (len >= MIN_LEN).then_some(Hit {
            c: Carved {
                offset: at,
                len,
                ext,
                complete,
            },
            small,
        })
    }

    /// End of a fragment: next file header or first empty block, at the latest `max`
    /// (break point of the structure, end of the free area or [`FRAGMENT_CAP`]).
    fn fragment_end(&self, s: &mut Src<'_>, max: u64) -> u64 {
        let step = self.block;
        let mut off = step;
        while off < max {
            let n = step.min(max - off).min(1 << 16) as usize;
            match s.get(off, n) {
                Some(b) if b.iter().all(|&x| x == 0) => return off,
                Some(b) if b.len() >= 16 && sniff(b).is_some() => return off,
                Some(_) => {}
                None => return off,
            }
            off += step;
        }
        max
    }
}

fn read_full(dev: &dyn BlockDevice, mut off: u64, buf: &mut [u8]) -> usize {
    let mut n = 0;
    while n < buf.len() {
        match dev.read_at(off, &mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => {
                n += k;
                off += k as u64;
            }
        }
    }
    n
}

// ------------------------------------------------------------------ read window

/// Read window over a candidate: offsets relative to the file start, never beyond `limit`.
struct Src<'a> {
    dev: &'a dyn BlockDevice,
    base: u64,
    limit: u64,
    buf: Vec<u8>,
    at: u64,
    /// Size of the next read window: start small, double on every reload up to
    /// [`WINDOW`]. Most candidates fail in the first bytes; a full window
    /// per candidate would mean hundreds of times more reading than data with headers in every block.
    win: usize,
    /// An access reached beyond `limit` or the device: the file is truncated.
    short: bool,
    /// Dimensions of an image (width, height) according to the header, for [`CarveOptions::min_pixels`].
    dims: Option<(u64, u64)>,
}

const WINDOW: usize = 256 << 10;
const FIRST_WINDOW: usize = 4 << 10;

impl<'a> Src<'a> {
    fn new(dev: &'a dyn BlockDevice, base: u64, limit: u64) -> Src<'a> {
        Src {
            dev,
            base,
            limit: limit.min(dev.size().saturating_sub(base)),
            buf: Vec::new(),
            at: 0,
            win: FIRST_WINDOW,
            short: false,
            dims: None,
        }
    }

    /// Bytes from `off` up to the window end (at least one), `None` at the end.
    fn chunk(&mut self, off: u64) -> Option<&[u8]> {
        self.chunk_min(off, 1)
    }

    /// Like [`Src::chunk`]; must be read anew, then at least `min` bytes.
    fn chunk_min(&mut self, off: u64, min: usize) -> Option<&[u8]> {
        if off >= self.limit {
            self.short = true;
            return None;
        }
        let end = self.at.saturating_add(self.buf.len() as u64);
        if off < self.at || off >= end {
            let want = (self.win.max(min) as u64).min(self.limit - off) as usize;
            self.win = (self.win * 2).min(WINDOW);
            self.buf.resize(want, 0);
            let got = read_full(self.dev, self.base + off, &mut self.buf);
            self.buf.truncate(got);
            self.at = off;
            if got == 0 {
                self.short = true;
                return None;
            }
        }
        self.buf.get((off - self.at) as usize..)
    }

    /// Exactly `len` bytes from `off` (`len` at most half a window).
    fn get(&mut self, off: u64, len: usize) -> Option<&[u8]> {
        if len > WINDOW / 2 || off.checked_add(len as u64)? > self.limit {
            self.short = true;
            return None;
        }
        let have = self.chunk(off)?.len();
        if have < len {
            // Realign the window at `off`.
            self.at = u64::MAX;
            self.buf.clear();
            if self.chunk_min(off, len)?.len() < len {
                self.short = true;
                return None;
            }
        }
        self.chunk(off)?.get(..len)
    }

    /// Exactly `len` bytes from `off`, directly from the device, without moving the read window: for
    /// samples far away from the current search point (checking foreign ends), which would otherwise
    /// reload a window up to [`WINDOW`] every time.
    fn peek(&self, off: u64, len: usize) -> Option<Vec<u8>> {
        if off.checked_add(len as u64)? > self.limit {
            return None;
        }
        let end = self.at.saturating_add(self.buf.len() as u64);
        if off >= self.at && off + len as u64 <= end {
            let i = (off - self.at) as usize;
            return Some(self.buf[i..i + len].to_vec());
        }
        let mut b = vec![0u8; len];
        (read_full(self.dev, self.base + off, &mut b) == len).then_some(b)
    }

    fn u8(&mut self, off: u64) -> Option<u8> {
        self.chunk(off).map(|c| c[0])
    }
    fn be16(&mut self, off: u64) -> Option<u64> {
        self.get(off, 2)
            .map(|b| u64::from(u16::from_be_bytes([b[0], b[1]])))
    }
    fn be32(&mut self, off: u64) -> Option<u64> {
        self.get(off, 4)
            .map(|b| u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])))
    }
    fn be64(&mut self, off: u64) -> Option<u64> {
        let b = self.get(off, 8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Some(u64::from_be_bytes(a))
    }
    fn le16(&mut self, off: u64) -> Option<u64> {
        self.get(off, 2)
            .map(|b| u64::from(u16::from_le_bytes([b[0], b[1]])))
    }
    fn le32(&mut self, off: u64) -> Option<u64> {
        self.get(off, 4)
            .map(|b| u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
    }
    fn le64(&mut self, off: u64) -> Option<u64> {
        let b = self.get(off, 8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Some(u64::from_le_bytes(a))
    }
    fn starts(&mut self, off: u64, pat: &[u8]) -> bool {
        self.get(off, pat.len()) == Some(pat)
    }
    /// CRC-32 over `from..to`; `None` if the range is not fully readable.
    fn crc32(&mut self, from: u64, to: u64) -> Option<u32> {
        let mut crc = crc32fast::Hasher::new();
        let mut p = from;
        while p < to {
            let c = self.chunk(p)?;
            let n = c.len().min((to - p) as usize);
            crc.update(&c[..n]);
            p += n as u64;
        }
        Some(crc.finalize())
    }
    /// Window over an attachment from `off` (at most `len` bytes) of the same file.
    fn sub(&self, off: u64, len: u64) -> Src<'a> {
        Src::new(
            self.dev,
            self.base + off,
            len.min(self.limit.saturating_sub(off)),
        )
    }
}

// ------------------------------------------------------------------ detection

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Jpeg,
    Png,
    Gif,
    Bmp,
    Riff,
    Bmff,
    Tiff,
    Matroska,
    Pdf,
    Zip,
    Ole,
    SevenZ,
    Rar,
    Rtf,
    Sqlite,
    OneNote,
    Evtx,
    Regf,
    VmDisk,
}

/// Result of the structure check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// End from the structure: length of the file.
    Complete(u64),
    /// Fragment: the structure is valid up to here, then it breaks off.
    Hard(u64),
    /// Fragment whose start up to here is backed by a checked chain (checksums of the
    /// headers, offsets): exactly this length, without searching for an earlier end.
    Checked(u64),
    /// Fragment with unknown end.
    Open,
    /// No usable find.
    No,
}

/// Cheap pre-check at the block start (`h` at least 16 bytes).
fn sniff(h: &[u8]) -> Option<Kind> {
    match h[0] {
        0xFF if h[1] == 0xD8 && h[2] == 0xFF => {
            matches!(h[3], 0xC0..=0xC2 | 0xC4 | 0xDB | 0xDD | 0xE0..=0xEF | 0xFE)
                .then_some(Kind::Jpeg)
        }
        0x89 if h.starts_with(b"\x89PNG\r\n\x1a\n") && &h[12..16] == b"IHDR" => Some(Kind::Png),
        b'G' if (h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a"))
            && (h[6] | h[7]) != 0
            && (h[8] | h[9]) != 0 =>
        {
            Some(Kind::Gif)
        }
        b'B' if h[1] == b'M'
            && h[6..10] == [0; 4]
            && matches!(h[14], 12 | 40 | 52 | 56 | 108 | 124)
            && h[15] == 0 =>
        {
            Some(Kind::Bmp)
        }
        b'R' if h.starts_with(b"RIFF") && matches!(&h[8..12], b"WEBP" | b"AVI " | b"WAVE") => {
            Some(Kind::Riff)
        }
        b'R' if h.starts_with(b"Rar!\x1a\x07") && (h[6] == 0 || (h[6] == 1 && h[7] == 0)) => {
            Some(Kind::Rar)
        }
        b'7' if h.starts_with(b"7z\xBC\xAF\x27\x1C") && h[6] == 0 => Some(Kind::SevenZ),
        0x1A if h[1..4] == [0x45, 0xDF, 0xA3] && h[4] != 0 => Some(Kind::Matroska),
        b'E' if h.starts_with(b"ElfFile\0") => Some(Kind::Evtx),
        b'r' if h.starts_with(b"regf") => Some(Kind::Regf),
        b'%' if h.starts_with(b"%PDF-") && h[5].is_ascii_digit() && h[6] == b'.' => Some(Kind::Pdf),
        b'P' if h.starts_with(b"PK\x03\x04") && h[5] == 0 && h[4] <= 63 => Some(Kind::Zip),
        0xD0 if h.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) => Some(Kind::Ole),
        b'{' if h.starts_with(b"{\\rtf1") => Some(Kind::Rtf),
        b'S' if h.starts_with(b"SQLite format 3\0") => Some(Kind::Sqlite),
        0xE4 | 0xA1
            if h.starts_with(&flown6_onenote::store::GUID_ONE.0)
                || h.starts_with(&flown6_onenote::store::GUID_ONETOC2.0) =>
        {
            Some(Kind::OneNote)
        }
        b'<' | b'K' | b'v' | b'Q' | b'c' if vm::sniff(h) => Some(Kind::VmDisk),
        b'I' if h.starts_with(b"II*\0") => Some(Kind::Tiff),
        b'M' if h.starts_with(b"MM\0*") => Some(Kind::Tiff),
        0 if h[1] == 0
            && &h[4..8] == b"ftyp"
            && (h[2] != 0 || h[3] >= 12)
            && h[2] < 2
            && h[8..12]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b' ') =>
        {
            Some(Kind::Bmff)
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
