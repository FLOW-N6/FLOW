//! Flow of an acquisition: open source → read (with automatic repair level) → hash →
//! write → finalize → verify → report.

use crate::aff4::{Aff4Options, Aff4State, Aff4Writer};
use crate::ewf::{EwfOptions, EwfState, EwfWriter};
use crate::hash::{Digests, HashSet, MultiHasher};
use crate::map::{RescueMap, St, source_comment, source_serial};
use crate::raw::RawWriter;
use crate::report::{Report, Target, Verification};
use crate::rescue::{RescueParams, Rescuer, StreamErr, StreamReader, is_device_gone, level_name};
use crate::source::{Source, SourceInfo, open_source};
use crate::util::{BadRange, Finish, ImageWriter, Pace, Suspended, iso, now_secs};
use crate::{AcquireError, Compression, Format, Metadata, Repair, Result};
use flown6_guard::problems::{Collector, Problem};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Block size for normal reading.
const BLOCK: usize = 1 << 20;
/// Blocks in flight between reading and hashing/writing (see `stream`).
const PIPELINE_BLOCKS: usize = 2;
/// No real disk reports a larger size (64 PiB); more is a broken size value.
const MAX_SOURCE: u64 = 1 << 56;

/// Environment variable for [`Options::give_up_secs`].
pub const GIVE_UP_ENV: &str = "FLOWN6_GIVE_UP_SECS";
/// Environment variable for [`Options::device_wait_secs`].
pub const DEVICE_WAIT_ENV: &str = "FLOWN6_DEVICE_WAIT_SECS";
/// Environment variable for [`Options::checkpoint_secs`].
pub const CHECKPOINT_ENV: &str = "FLOWN6_CHECKPOINT_SECS";
/// Default interval of the periodic checkpoints (seconds) …
pub const CHECKPOINT_SECS: u64 = 30;
/// … and at the latest after this many bytes.
pub const CHECKPOINT_BYTES: u64 = 4 << 30;

fn env_secs(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub source: PathBuf,
    /// Target without or with extension (`/fall/asservat1`, `/fall/asservat1.E01`).
    pub target: PathBuf,
    pub format: Format,
    pub compression: Compression,
    pub hashes: HashSet,
    /// Segment size. `None`: E01 1.5 GiB, raw one file; `Some(0)`: no segmentation (one file).
    #[serde(default)]
    pub segment_size: Option<u64>,
    pub repair: Repair,
    /// Retries per unreadable sector (default by mode).
    #[serde(default)]
    pub retries: Option<u32>,
    pub verify: bool,
    /// Read the source again after the acquisition and compare (only sensible without read errors).
    #[serde(default)]
    pub verify_source: bool,
    /// Resume an interrupted rescue.
    #[serde(default)]
    pub resume: bool,
    /// Keep the raw intermediate image of a rescue (otherwise deleted after successful conversion).
    #[serde(default)]
    pub keep_rescue_image: bool,
    #[serde(default)]
    pub metadata: Metadata,
    /// For encrypted volumes: also or only the decrypted image (ADR 0023).
    #[serde(default)]
    pub decrypt: crate::Decrypt,
    /// Software write block for the disk of the source during the acquisition (ADR 0035).
    #[serde(default)]
    pub write_block: bool,
    /// Windows: read a mounted volume from a shadow copy (consistent state,
    /// ADR 0061).
    #[serde(default)]
    pub snapshot: bool,
    /// Keys for unlocking; never serialized.
    #[serde(skip)]
    pub keys: flown6_image::crypt::Keys,
    /// How long (seconds) to wait for a vanished disk (default 60,
    /// if not given from `FLOWN6_DEVICE_WAIT_SECS`).
    #[serde(default)]
    pub device_wait_secs: Option<u64>,
    /// If the disk delivers nothing for this long (seconds, default 3600, if not given from
    /// `FLOWN6_GIVE_UP_SECS`) and for at least 1000 attempts in a row, it is
    /// given up: the rest counts as unreadable, the map stays (resumable).
    #[serde(default)]
    pub give_up_secs: Option<u64>,
    /// Periodic checkpoint during the normal pass (resume state after a crash or power
    /// failure, ADR 0021 addendum): every this many seconds (default 30, if not given from
    /// `FLOWN6_CHECKPOINT_SECS`; 0 = no periodic checkpoints).
    #[serde(default)]
    pub checkpoint_secs: Option<u64>,
    /// … and at the latest after this many bytes (default 4 GiB).
    #[serde(default)]
    pub checkpoint_bytes: Option<u64>,
}

impl Options {
    pub fn new(source: PathBuf, target: PathBuf, format: Format) -> Options {
        Options {
            source,
            target,
            format,
            compression: match format {
                Format::Aff4 => Compression::Snappy,
                Format::E01 => Compression::Fast,
                Format::Raw => Compression::None,
            },
            hashes: HashSet::default(),
            segment_size: None,
            repair: Repair::Auto,
            retries: None,
            verify: true,
            verify_source: false,
            resume: false,
            keep_rescue_image: false,
            metadata: Metadata::default(),
            decrypt: crate::Decrypt::None,
            write_block: false,
            snapshot: false,
            keys: flown6_image::crypt::Keys::default(),
            device_wait_secs: None,
            give_up_secs: None,
            checkpoint_secs: None,
            checkpoint_bytes: None,
        }
    }

    /// Interval of the periodic checkpoints: option, otherwise `FLOWN6_CHECKPOINT_SECS`,
    /// otherwise 30 s; `None` = off.
    pub fn checkpoint_interval(&self) -> Option<Duration> {
        let secs = self
            .checkpoint_secs
            .or_else(|| env_secs(CHECKPOINT_ENV))
            .unwrap_or(CHECKPOINT_SECS);
        (secs > 0).then(|| Duration::from_secs(secs))
    }

    /// Waiting time for a vanished device: option, otherwise `FLOWN6_DEVICE_WAIT_SECS`, otherwise 60 s.
    pub fn device_wait(&self) -> Duration {
        self.device_wait_secs
            .or_else(|| env_secs(DEVICE_WAIT_ENV))
            .map_or(crate::rescue::DEVICE_WAIT, Duration::from_secs)
    }

    /// Time without success until giving up: option, otherwise `FLOWN6_GIVE_UP_SECS`, otherwise 1 h.
    pub fn give_up(&self) -> Duration {
        self.give_up_secs
            .or_else(|| env_secs(GIVE_UP_ENV))
            .map_or(crate::rescue::GIVE_UP_AFTER, Duration::from_secs)
    }

    /// Rescue directly into the target file (raw without segments): the image is also the working file.
    fn direct_raw(&self) -> bool {
        self.format == Format::Raw && !self.segment_size.is_some_and(|s| s > 0)
    }
}

/// Messages during an acquisition.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum Event {
    /// `open`, `acquire`, `rescue`, `convert`, `hash`, `verify`, `verify-source`, `done`.
    #[serde(rename_all = "camelCase")]
    Phase { phase: String, label: String },
    #[serde(rename_all = "camelCase")]
    Progress {
        phase: String,
        done: u64,
        total: u64,
        bad_bytes: u64,
        level: u8,
        /// Bytes per second (moving).
        rate: f64,
    },
    #[serde(rename_all = "camelCase")]
    Log { message: String },
}

struct Paths {
    /// Base for report and working files (without extension).
    base: PathBuf,
    /// First target file.
    first: PathBuf,
}

fn strip_ext(p: &Path, exts: &[&str]) -> PathBuf {
    match p.extension().and_then(|e| e.to_str()) {
        Some(e) if exts.iter().any(|x| x.eq_ignore_ascii_case(e)) => p.with_extension(""),
        _ => p.to_path_buf(),
    }
}

/// Default segment size for E01.
pub const DEFAULT_E01_SEGMENT: u64 = 1536 << 20;

/// Extensions of image formats: removed from the target before the format's own extension is
/// added (`A1.E01` as raw → `A1.raw`, not a raw file named `.E01`).
const IMAGE_EXTS: &[&str] = &[
    "e01", "ex01", "aff4", "aff4l", "zip", "raw", "dd", "img", "001",
];
/// Extensions an unsegmented raw (dd) image keeps as given.
const RAW_EXTS: &[&str] = &["raw", "dd", "img", "bin"];

fn paths(o: &Options) -> Paths {
    match o.format {
        Format::E01 => {
            let first = crate::ewf::first_segment(&strip_ext(&o.target, IMAGE_EXTS));
            Paths {
                base: first.with_extension(""),
                first,
            }
        }
        Format::Aff4 => {
            let first = crate::aff4::target_file(&strip_ext(&o.target, IMAGE_EXTS));
            Paths {
                base: first.with_extension(""),
                first,
            }
        }
        Format::Raw => {
            if o.segment_size.is_some_and(|s| s > 0) {
                let base = strip_ext(&o.target, IMAGE_EXTS);
                Paths {
                    first: crate::util::numbered(&base, 1),
                    base,
                }
            } else {
                // Only a raw extension is kept; anything else (another image format, a dotted
                // name like `Case.2026.0815`) gets `.raw`.
                let keep = o
                    .target
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| RAW_EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)));
                let first = if keep {
                    o.target.clone()
                } else {
                    suffixed(&strip_ext(&o.target, IMAGE_EXTS), ".raw")
                };
                Paths {
                    base: strip_ext(&first, &["raw", "dd", "img"]),
                    first,
                }
            }
        }
    }
}

/// Suffixes of the files written next to an image under its base name (report, error log,
/// maps, rescue intermediate image, resume state, logical hash list). All formats with the
/// same base name share them.
pub const SIDE_FILES: &[&str] = &[
    ".acquire.json",
    ".acquire.txt",
    ".errors.jsonl",
    ".map",
    ".rescue.map",
    ".rescue.raw",
    ".resume.json",
    ".files.csv",
];

/// The first image file an acquisition with `o` writes.
pub fn first_image_file(o: &Options) -> PathBuf {
    paths(o).first
}

/// Existing files an acquisition with `o` would write: the image itself, further segments
/// (`.E02…`, `.002…`) and the files next to it ([`SIDE_FILES`]); with `--decrypt both` also
/// those of `<name>-decrypted`. Images and reports are never overwritten: a start without
/// `--resume` is refused while this list is not empty.
pub fn target_conflicts(o: &Options, size: Option<u64>) -> Vec<PathBuf> {
    let mut out = conflicts_of(o, size);
    if o.decrypt == crate::Decrypt::Both {
        let mut o2 = o.clone();
        o2.target = decrypted_target(o);
        o2.decrypt = crate::Decrypt::None;
        out.extend(conflicts_of(&o2, size));
    }
    out
}

fn conflicts_of(o: &Options, size: Option<u64>) -> Vec<PathBuf> {
    let p = paths(o);
    let mut out: Vec<PathBuf> = Vec::new();
    if p.first.exists() {
        out.push(p.first.clone());
    }
    out.extend(side_conflicts(&p.base));
    out.extend(later_segments(o, &p, size));
    out.sort();
    out.dedup();
    out
}

/// Existing files that the further segments of the image would use: E01 `<name>.E02 … .ZZZ`,
/// raw `<name>.002 …`. `size` (source size, if known) limits the check to the segments the
/// image can have.
fn later_segments(o: &Options, p: &Paths, size: Option<u64>) -> Vec<PathBuf> {
    let seg = match (o.format, o.segment_size) {
        (Format::E01, None) => DEFAULT_E01_SEGMENT,
        (Format::E01, Some(s)) if s > 0 => s.max(crate::ewf::MIN_SEGMENT),
        (Format::Raw, Some(s)) if s > 0 => s,
        _ => return Vec::new(),
    };
    // With a known size exactly the segments the image will have, otherwise the usual range.
    let last = match (size, o.format) {
        // One more: segment headers and uncompressible data can need a little more room.
        (Some(n), _) => usize::try_from(n.div_ceil(seg)).map_or(usize::MAX, |n| n + 1),
        (None, Format::E01) => 99,
        (None, _) => 999,
    }
    .min(100_000);
    let name = |n: usize| match o.format {
        Format::E01 => crate::ewf::segment_ext(n).map(|e| p.first.with_extension(e)),
        _ => Some(crate::util::numbered(&p.base, n)),
    };
    (2..=last).map_while(name).filter(|f| f.exists()).collect()
}

/// The compression written for `format`, or why it does not fit: E01 `none`/`fast`/`best`
/// (zlib), AFF4 `none`/`snappy`/`lz4`/`deflate` (`fast`/`best` stand for snappy/deflate), raw
/// only `none`.
pub fn effective_compression(
    format: Format,
    c: Compression,
) -> std::result::Result<Compression, String> {
    match (format, c) {
        (Format::E01, Compression::None | Compression::Fast | Compression::Best) => Ok(c),
        (Format::E01, _) => Err(format!(
            "Compression `{}` does not exist for E01 – none, fast or best",
            c.as_str()
        )),
        (Format::Aff4, _) => Ok(crate::aff4::stream_compression(c)),
        (Format::Raw, Compression::None) => Ok(c),
        (Format::Raw, _) => Err(format!(
            "A raw image is not compressed – compression `{}` is not possible (none)",
            c.as_str()
        )),
    }
}

/// The segment size written (`None`: one file): E01 at least [`crate::ewf::MIN_SEGMENT`],
/// default [`DEFAULT_E01_SEGMENT`]; AFF4 is always one container.
pub fn effective_segment_size(format: Format, asked: Option<u64>) -> Option<u64> {
    match (format, asked) {
        (Format::E01, None) => Some(DEFAULT_E01_SEGMENT),
        (Format::E01, Some(s)) => (s > 0).then(|| s.max(crate::ewf::MIN_SEGMENT)),
        (Format::Aff4, _) => None,
        (Format::Raw, s) => s.filter(|s| *s > 0),
    }
}

/// Input error for existing files a start would overwrite (see [`target_conflicts`]).
pub fn conflict_error(c: &[PathBuf]) -> AcquireError {
    const SHOWN: usize = 5;
    let mut names: Vec<String> = c
        .iter()
        .take(SHOWN)
        .map(|f| f.display().to_string())
        .collect();
    if c.len() > SHOWN {
        names.push(format!("… ({} more)", c.len() - SHOWN));
    }
    let resumable = c.iter().any(|f| {
        let n = f.to_string_lossy();
        n.ends_with(".resume.json") || n.ends_with(".map")
    });
    AcquireError::Input(format!(
        "{} already exist(s) – images and their reports are never overwritten; choose another target name{}",
        names.join(", "),
        if resumable {
            " (or continue the interrupted acquisition with resume)"
        } else {
            ""
        }
    ))
}

/// Existing report and working files next to `base` ([`SIDE_FILES`]).
pub fn side_conflicts(base: &Path) -> Vec<PathBuf> {
    SIDE_FILES
        .iter()
        .map(|s| suffixed(base, s))
        .filter(|f| f.exists())
        .collect()
}

fn suffixed(base: &Path, suffix: &str) -> PathBuf {
    let mut s = base.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Free space at the target (bytes), if determinable.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: c is a valid C string; st is fully written by statvfs.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        Some(st.f_bavail as u64 * st.f_frsize as u64)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let w: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut free = 0u64;
        // SAFETY: w is NUL-terminated; the output pointer points to a u64.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        None
    }
}

fn make_writer(
    o: &Options,
    p: &Paths,
    src: &dyn Source,
    media_size: u64,
) -> io::Result<Box<dyn ImageWriter>> {
    let info = src.info();
    Ok(match o.format {
        Format::E01 => Box::new(EwfWriter::create(
            &p.first,
            EwfOptions {
                compression: o.compression,
                segment_size: o.segment_size.unwrap_or(DEFAULT_E01_SEGMENT),
                sector_size: src.sector_size(),
                sectors_per_chunk: E01_SECTORS_PER_CHUNK,
                media_size,
            },
            &o.metadata,
            info,
        )?),
        Format::Aff4 => Box::new(Aff4Writer::create(
            &p.first,
            Aff4Options {
                compression: o.compression,
                chunk_size: AFF4_CHUNK as u32,
                chunks_per_segment: 2048,
                media_size,
                sector_size: src.sector_size(),
            },
        )?),
        Format::Raw => Box::new(RawWriter::create(&p.base_or_first(o), o.segment_size)?),
    })
}

impl Paths {
    /// raw: unsplit the target file, split the base without number.
    fn base_or_first(&self, o: &Options) -> PathBuf {
        if o.segment_size.is_some_and(|s| s > 0) {
            self.base.clone()
        } else {
            self.first.clone()
        }
    }
}

/// Block size when verifying.
const VERIFY_BLOCK: usize = 4 << 20;
/// Sectors per E01 chunk written by FLOW.
const E01_SECTORS_PER_CHUNK: u32 = 64;
/// Chunk size of the AFF4 image stream written by FLOW.
const AFF4_CHUNK: usize = 32 * 1024;

/// Reads a finished image with the readers from `flown6-image` and computes its hashes.
///
/// Container images (E01, AFF4, …) are read ahead by several threads, each decompressing its
/// own blocks; the hashes still see the bytes strictly in order. One reader alone is bound by
/// decompression on one core and was far slower than the acquisition itself.
pub fn verify_image(
    first: &Path,
    set: HashSet,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<(Digests, u64)> {
    let c = flown6_image::open_container(first).map_err(|e| AcquireError::Verify(e.to_string()))?;
    verify_container(c, set, on, cancel)
}

/// [`verify_image`] for a raw image: read as raw whatever its content looks like. A raw image of
/// a medium that starts with an archive or ends with a VHD footer would otherwise be opened as
/// that format and fail the verification.
pub fn verify_raw_image(
    first: &Path,
    set: HashSet,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<(Digests, u64)> {
    let (dev, files) = flown6_image::container::raw::open(first)
        .map_err(|e| AcquireError::Verify(e.to_string()))?;
    let c = flown6_image::Container::Block {
        device: Arc::new(dev),
        kind: "raw".into(),
        files,
    };
    verify_container(c, set, on, cancel)
}

/// Opens the image just written past the file cache; the error says why that is not possible.
fn open_uncached(
    first: &Path,
    format: Format,
) -> std::result::Result<flown6_image::Container, String> {
    match flown6_image::open_container_uncached(first) {
        Ok(flown6_image::Container::Block {
            device,
            kind,
            files,
        }) if format != Format::Raw || kind == "raw" => Ok(flown6_image::Container::Block {
            device,
            kind,
            files,
        }),
        Ok(c) if format != Format::Raw => Ok(c),
        Ok(_) => Err("the content of the raw image looks like another image or archive".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// [`verify_image`] of an already opened container.
fn verify_container(
    c: flown6_image::Container,
    set: HashSet,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<(Digests, u64)> {
    let flown6_image::Container::Block { device, kind, .. } = c else {
        return Err(AcquireError::Verify("no block image".into()));
    };
    let size = device.size();
    // Raw images need no decompression: more readers would only add seeks (hard disks).
    let readers = if kind == "raw" {
        1
    } else {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8)
    };
    let mut h = MultiHasher::new(set);
    let mut pace = Pace::new();
    let dev = device.as_ref();
    let mut on_block = |pos: u64, data: &[u8]| -> Result<()> {
        if cancel.load(Ordering::Relaxed) {
            return Err(AcquireError::Cancelled);
        }
        h.update(data);
        let done = pos + data.len() as u64;
        if let Some(rate) = pace.due(done, done == size) {
            // Damaged containers read unreadable chunks as zeros: count them so that a
            // hash over a damaged image is not mistaken for a clean one.
            let bad_bytes = dev
                .damaged_ranges()
                .iter()
                .map(|r| r.1)
                .fold(0u64, u64::saturating_add);
            on(Event::Progress {
                phase: "verify".into(),
                done,
                total: size,
                bad_bytes,
                level: 0,
                rate,
            });
        }
        Ok(())
    };
    read_ordered(dev, size, VERIFY_BLOCK, readers, &mut on_block)?;
    for w in device.warnings() {
        on(Event::Log {
            message: format!("Image damaged: {w}"),
        });
    }
    Ok((h.finish(), size))
}

/// Reads `dev` from 0 to `size` in blocks of `block` bytes with `readers` threads (read-ahead
/// bounded to two blocks per reader) and hands the blocks to `f` strictly in order.
fn read_ordered(
    dev: &dyn flown6_image::BlockDevice,
    size: u64,
    block: usize,
    readers: usize,
    f: &mut dyn FnMut(u64, &[u8]) -> Result<()>,
) -> Result<()> {
    use std::collections::BTreeMap;
    use std::sync::{Condvar, Mutex};
    let read = |pos: u64, buf: &mut [u8]| -> Result<()> {
        dev.read_exact_at(pos, buf)
            .map_err(|e| AcquireError::Verify(format!("Image not readable at byte {pos}: {e}")))
    };
    let blocks = size.div_ceil(block as u64);
    let len_of = |i: u64| (size - i * block as u64).min(block as u64) as usize;
    if readers <= 1 || blocks <= 1 {
        let mut buf = vec![0u8; block];
        for i in 0..blocks {
            let n = len_of(i);
            read(i * block as u64, &mut buf[..n])?;
            f(i * block as u64, &buf[..n])?;
        }
        return Ok(());
    }
    struct State {
        ready: BTreeMap<u64, Result<Vec<u8>>>,
        /// Next block the consumer needs.
        consumed: u64,
        /// Next block a reader takes.
        next: u64,
        free: Vec<Vec<u8>>,
        stop: bool,
    }
    let window = 2 * readers as u64;
    let st = Mutex::new(State {
        ready: BTreeMap::new(),
        consumed: 0,
        next: 0,
        free: Vec::new(),
        stop: false,
    });
    let cv = Condvar::new();
    let lock = || st.lock().unwrap_or_else(|p| p.into_inner());
    std::thread::scope(|s| {
        for _ in 0..readers {
            s.spawn(|| {
                loop {
                    let (i, mut buf) = {
                        let mut g = lock();
                        while !g.stop && g.next < blocks && g.next >= g.consumed + window {
                            g = cv.wait(g).unwrap_or_else(|p| p.into_inner());
                        }
                        if g.stop || g.next >= blocks {
                            return;
                        }
                        let i = g.next;
                        g.next += 1;
                        (i, g.free.pop().unwrap_or_default())
                    };
                    let n = len_of(i);
                    buf.resize(n, 0);
                    // A panic in container code must not leave the consumer waiting.
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        read(i * block as u64, &mut buf)
                    }))
                    .unwrap_or_else(|_| {
                        Err(AcquireError::Verify(format!(
                            "Image reader crashed at byte {}",
                            i * block as u64
                        )))
                    });
                    lock().ready.insert(i, r.map(|()| buf));
                    cv.notify_all();
                }
            });
        }
        let out = (|| {
            for i in 0..blocks {
                let r = {
                    let mut g = lock();
                    loop {
                        if let Some(r) = g.ready.remove(&i) {
                            break r;
                        }
                        g = cv.wait(g).unwrap_or_else(|p| p.into_inner());
                    }
                };
                let buf = r?;
                f(i * block as u64, &buf)?;
                let mut g = lock();
                g.consumed = i + 1;
                g.free.push(buf);
                drop(g);
                cv.notify_all();
            }
            Ok(())
        })();
        lock().stop = true;
        cv.notify_all();
        out
    })
}

pub(crate) fn phase(on: &mut dyn FnMut(Event), phase: &str, label: &str) {
    on(Event::Phase {
        phase: phase.into(),
        label: label.into(),
    });
}

pub(crate) fn log(on: &mut dyn FnMut(Event), msg: impl Into<String>) {
    on(Event::Log {
        message: msg.into(),
    });
}

/// Result of reading.
struct Acquired {
    digests: Digests,
    /// Hashes over the source bytes alone when the image was padded to whole sectors.
    source_digests: Option<Digests>,
    bad: Vec<BadRange>,
    files: Vec<PathBuf>,
}

/// Normal pass (level 0/1). `Ok(None)` means: switch to rescue.
#[allow(clippy::too_many_arguments)]
fn stream(
    o: &Options,
    p: &Paths,
    src: &mut dyn Source,
    media_size: u64,
    report: &mut Report,
    probs: &mut Collector,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
    started: i64,
    resume: Option<&ResumeState>,
) -> Result<Option<Acquired>> {
    let size = src.size();
    let mut hasher = MultiHasher::new(o.hashes);
    // Resuming (E01/AFF4): read back the partial image (hashes), then continue from its end.
    let (writer, start, carried) = match resume {
        Some(rs) => {
            phase(on, "resume", "Checking the partial image and resuming");
            log(
                on,
                format!(
                    "Resuming: checking {} bytes in the partial image, then continuing from byte {}",
                    rs.kept,
                    rs.kept.min(size)
                ),
            );
            let w = resume_writer(o, p, rs, &mut hasher, on, cancel)?;
            (w, rs.kept, rs.bad.clone())
        }
        None => (
            make_writer(o, p, src, media_size).map_err(|e| AcquireError::Write {
                path: p.first.clone(),
                source: e,
            })?,
            0,
            Vec::new(),
        ),
    };
    let info = src.info().clone();
    let ss = src.sector_size() as usize;
    let block = (BLOCK / ss).max(1) * ss;
    let mut reader = StreamReader::new(src, o.repair, o.retries, cancel)
        .with_limits(o.device_wait(), o.give_up());
    reader.bad_bytes = carried.iter().map(|r| r.1).sum();
    reader.bad = carried;
    let mut pos = start.min(size);
    let mut pace = Pace::new();
    // If the disk reads very slowly, the blocks get smaller: progress and cancellation
    // thus stay at a one-second pace.
    let mut cur = block;
    let mut cp = Checkpointer::new(o, p, &info, size, media_size, start);
    phase(on, "acquire", "Reading and writing");
    // Reading overlaps with hashing and writing: a worker thread hashes and writes a block
    // while the next one is read (a few blocks in flight, in order). After the worker has
    // ended, `written` is exactly what the writer has taken; that is the resume position.
    // The worker also writes the periodic checkpoints; with each block it gets the
    // unreadable ranges if they changed since the previous block.
    type Block = (Vec<u8>, usize, Option<Vec<BadRange>>);
    let (outcome, write_err, written, worker) = std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Block>(PIPELINE_BLOCKS);
        let (free_tx, free_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        for _ in 0..=PIPELINE_BLOCKS {
            let _ = free_tx.send(vec![0u8; block]);
        }
        let (mut w, mut h) = (writer, hasher);
        let mut written = pos;
        let cp = &mut cp;
        let mut bad_seen = reader.bad.clone();
        let handle = s.spawn(move || {
            for (b, n, bad) in rx {
                h.update(&b[..n]);
                if let Err(e) = w.write(&b[..n]) {
                    return (w, h, written, Some(e));
                }
                written += n as u64;
                if let Some(bad) = bad {
                    bad_seen = bad;
                }
                if cp.due(written) {
                    cp.save(w.as_mut(), &bad_seen, written);
                }
                let _ = free_tx.send(b);
            }
            (w, h, written, None)
        });
        let mut bad_sent = (reader.bad.len(), reader.bad.last().copied());
        let outcome: std::result::Result<(), StreamErr> = loop {
            if pos >= size {
                break Ok(());
            }
            if cancel.load(Ordering::Relaxed) {
                break Err(StreamErr::Cancelled);
            }
            // No free buffer: the worker stopped on a write error (reported below).
            let Ok(mut buf) = free_rx.recv() else {
                break Ok(());
            };
            let n = (size - pos).min(cur as u64) as usize;
            let t0 = Instant::now();
            if let Err(e) = reader.read_block(pos, &mut buf[..n]) {
                break Err(e);
            }
            let took = t0.elapsed();
            if took > Duration::from_secs(2) {
                cur = (cur / 2 / ss).max(1) * ss;
            } else if took < Duration::from_millis(200) {
                cur = (cur * 2).min(block);
            }
            for l in reader.log.drain(..) {
                log(on, l);
            }
            let now = (reader.bad.len(), reader.bad.last().copied());
            let bad = (now != bad_sent).then(|| reader.bad.clone());
            bad_sent = now;
            if tx.send((buf, n, bad)).is_err() {
                break Ok(());
            }
            pos += n as u64;
            if let Some(rate) = pace.due(pos, pos == size) {
                on(Event::Progress {
                    phase: "acquire".into(),
                    done: pos,
                    total: size,
                    bad_bytes: reader.bad_bytes,
                    level: reader.level(),
                    rate,
                });
            }
        };
        drop(tx);
        match handle.join() {
            Ok((w, h, written, err)) => (outcome, err, written, Some((w, h))),
            Err(_) => (outcome, None, pos, None),
        }
    });
    let Some((mut writer, mut hasher)) = worker else {
        return Err(AcquireError::Write {
            path: p.first.clone(),
            source: io::Error::other("the writer thread crashed"),
        });
    };
    // Everything read has been handed to the writer, unless writing failed: then only up to
    // `written`.
    pos = written;
    if let Some(e) = cp.error.take() {
        log(on, e);
    }
    if cp.saved > 0 {
        log(
            on,
            format!(
                "{} checkpoint(s) saved (resumable after a crash or power failure)",
                cp.saved
            ),
        );
    }
    let outcome = match write_err {
        Some(e) => Err(StreamErr::Fatal(AcquireError::Write {
            path: p.first.clone(),
            source: e,
        })),
        None => outcome,
    };
    for l in reader.log.drain(..) {
        log(on, l);
    }
    report.repair.level = report.repair.level.max(reader.level());
    report.repair.stats.read_errors += reader.stats.read_errors;
    report.repair.stats.recovered_sectors += reader.stats.recovered_sectors;
    report.repair.stats.slow_blocks += reader.stats.slow_blocks;
    report.repair.stats.reopens += reader.stats.reopens;
    report
        .repair
        .stats
        .levels
        .extend(reader.stats.levels.clone());
    note_limits(
        report,
        probs,
        reader.short_end,
        size,
        reader.gave_up.as_deref(),
    );
    let bad = std::mem::take(&mut reader.bad);
    drop(reader);
    match outcome {
        Ok(()) => {}
        Err(StreamErr::Escalate(reason)) => {
            writer.abort();
            if resume.is_some() || cp.saved > 0 {
                // The partial image is discarded: the rescue starts anew.
                drop_checkpoint(p);
            }
            log(on, format!("Switching to rescue: {reason}"));
            report.repair.stats.levels.push(crate::rescue::LevelChange {
                level: 2,
                name: level_name(2).into(),
                reason,
                offset: pos,
                at_ms: crate::util::now_ms(),
            });
            return Ok(None);
        }
        Err(StreamErr::Cancelled) => {
            writer.abort();
            drop_checkpoint(p);
            return Err(AcquireError::Cancelled);
        }
        Err(StreamErr::Fatal(e)) => {
            // Disk gone or target full: the partial image stays up to the last saved
            // state and can be resumed (raw as rescue with map, E01/AFF4 with
            // `<name>.resume.json`, ADR 0065); segmented raw is removed.
            let mut k = Keep {
                o,
                p,
                source: &info,
                size,
                media_size,
                sector: ss as u32,
                report,
                probs,
            };
            let e = k.suspend_or_abort(writer, e, pos, &bad);
            return Err(k.settle(e));
        }
    }
    // E01: pad to whole sectors (not again if the partial image already has it).
    let filled = size.max(start);
    // Hash state over exactly the source bytes, before the padding (only if this run
    // pads; a resumed partial image may already contain it).
    let source_digests = (media_size > filled).then(|| hasher.peek());
    if media_size > filled {
        let pad = vec![0u8; (media_size - filled) as usize];
        hasher.update(&pad);
        if let Err(e) = writer.write(&pad) {
            let mut k = Keep {
                o,
                p,
                source: &info,
                size,
                media_size,
                sector: ss as u32,
                report,
                probs,
            };
            let e = AcquireError::Write {
                path: p.first.clone(),
                source: e,
            };
            let e = k.suspend_or_abort(writer, e, pos, &bad);
            return Err(k.settle(e));
        }
    }
    let digests = hasher.finish();
    let finished = writer.finish_or_suspend(&Finish {
        digests: &digests,
        bad: &bad,
        meta: &o.metadata,
        source: &info,
        started,
        finished: now_secs(),
    });
    let files = match finished {
        Ok(files) => files,
        Err((err, suspended)) => {
            let e = AcquireError::Write {
                path: p.first.clone(),
                source: err,
            };
            let mut k = Keep {
                o,
                p,
                source: &info,
                size,
                media_size,
                sector: ss as u32,
                report,
                probs,
            };
            let e = match suspended {
                Some(s) => k.keep(s, e, media_size, &bad),
                None => e,
            };
            return Err(k.settle(e));
        }
    };
    Ok(Some(Acquired {
        digests,
        source_digests,
        bad,
        files,
    }))
}

/// Resume state of an interrupted E01/AFF4 acquisition: `<name>.resume.json` next to the
/// partial image (ADR 0065). The paths in it are relative to the target: partial image, state and map can
/// be moved together to another target and resumed there.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeState {
    pub version: u32,
    pub tool: String,
    pub format: Format,
    pub compression: Compression,
    #[serde(default)]
    pub segment_size: Option<u64>,
    pub source: String,
    /// Serial number of the source disk, if known: resuming with another disk of the same
    /// size would otherwise mix two disks in one image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_serial: Option<String>,
    pub source_size: u64,
    pub media_size: u64,
    /// This many bytes from byte 0 are safely in the partial image.
    pub kept: u64,
    /// Unreadable ranges in it (zeros in the partial image).
    #[serde(default)]
    pub bad: Vec<BadRange>,
    /// Why it was interrupted.
    pub reason: String,
    pub saved: String,
    /// State of the writer ([`EwfState`] or [`Aff4State`]).
    pub writer: serde_json::Value,
}

/// `<base>.resume.json`
pub fn resume_file(base: &Path) -> PathBuf {
    suffixed(base, ".resume.json")
}

impl ResumeState {
    pub fn load(path: &Path) -> io::Result<ResumeState> {
        let b = std::fs::read(path)?;
        serde_json::from_slice(&b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Written completely and durably, then renamed: after a crash or power failure either
    /// the old or the new state exists, never a half one.
    fn save(&self, path: &Path) -> io::Result<()> {
        use std::io::Write as _;
        let tmp = path.with_extension("json.tmp");
        let b = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let written = File::create(&tmp)
            .and_then(|mut f| {
                f.write_all(&b)?;
                f.sync_all()
            })
            .and_then(|()| std::fs::rename(&tmp, path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        crate::util::sync_dir(path.parent().unwrap_or(Path::new("")));
        Ok(())
    }
}

/// Removes the periodic checkpoint (resume state, map of a raw image) when the partial image
/// is gone (cancelled, discarded).
fn drop_checkpoint(p: &Paths) {
    let _ = std::fs::remove_file(resume_file(&p.base));
    let _ = std::fs::remove_file(suffixed(&p.base, ".map"));
}

/// Periodic checkpoints during the normal pass (ADR 0021 addendum): every
/// [`Options::checkpoint_interval`] or [`Options::checkpoint_bytes`] the writer makes its last
/// saved state durable ([`ImageWriter::checkpoint`]) and the state is written – E01/AFF4 as
/// `<base>.resume.json`, raw (one file) as map `<base>.map` (resumed as a rescue). Without
/// this, only a handled error (target full, disk gone) would leave a resume state; with it, a
/// killed process or a power failure loses at most the data since the last checkpoint. The
/// hash state is not saved: on resume the partial image is read back and hashed again.
struct Checkpointer<'a> {
    o: &'a Options,
    p: &'a Paths,
    source: &'a SourceInfo,
    size: u64,
    media_size: u64,
    every: Option<Duration>,
    every_bytes: u64,
    last: Instant,
    last_pos: u64,
    /// Checkpoints saved in this run.
    saved: u64,
    /// First error (only logged: the acquisition goes on, resumable from the last checkpoint).
    error: Option<String>,
}

impl<'a> Checkpointer<'a> {
    fn new(
        o: &'a Options,
        p: &'a Paths,
        source: &'a SourceInfo,
        size: u64,
        media_size: u64,
        start: u64,
    ) -> Checkpointer<'a> {
        let resumable = o.format != Format::Raw || o.direct_raw();
        let every = o.checkpoint_interval().filter(|_| resumable);
        Checkpointer {
            o,
            p,
            source,
            size,
            media_size,
            every,
            every_bytes: o.checkpoint_bytes.unwrap_or(CHECKPOINT_BYTES).max(1 << 20),
            last: Instant::now(),
            last_pos: start,
            saved: 0,
            error: None,
        }
    }

    fn due(&self, written: u64) -> bool {
        self.every.is_some_and(|d| {
            self.last.elapsed() >= d || written.saturating_sub(self.last_pos) >= self.every_bytes
        })
    }

    /// `written`: bytes handed to the writer; `bad`: unreadable ranges up to there.
    fn save(&mut self, w: &mut dyn ImageWriter, bad: &[BadRange], written: u64) {
        self.last = Instant::now();
        self.last_pos = written;
        let r = w.checkpoint().and_then(|s| match s {
            Some(s) => self.write_state(s, bad).map(|()| true),
            None => {
                // Not resumable (no state yet): no more attempts.
                self.every = None;
                Ok(false)
            }
        });
        match r {
            Ok(saved) => self.saved += u64::from(saved),
            Err(e) => {
                if self.error.is_none() {
                    self.error = Some(format!(
                        "Checkpoint not saved: {e} – resumable only from the last saved state"
                    ));
                }
            }
        }
    }

    fn write_state(&self, s: Suspended, bad: &[BadRange]) -> io::Result<()> {
        let kept = s.kept.min(self.media_size);
        let in_src = kept.min(self.size);
        let bad: Vec<BadRange> = bad
            .iter()
            .filter(|r| r.0 < in_src)
            .map(|r| (r.0, r.1.min(in_src - r.0)))
            .collect();
        match s.state {
            Some(writer) => ResumeState {
                version: 1,
                tool: crate::TOOL.into(),
                format: self.o.format,
                compression: self.o.compression,
                segment_size: self.o.segment_size,
                source: self.source.path.clone(),
                source_serial: self.source.serial.clone(),
                source_size: self.size,
                media_size: self.media_size,
                kept,
                bad,
                reason: "Periodic checkpoint (the acquisition did not finish)".into(),
                saved: iso(now_secs()),
                writer,
            }
            .save(&resume_file(&self.p.base)),
            None => {
                let path = suffixed(&self.p.base, ".map");
                let mut m = RescueMap::new(self.size);
                m.set(0, in_src, St::Finished);
                for (o, l) in &bad {
                    m.set(*o, *l, St::Bad);
                }
                m.save(
                    &path,
                    in_src,
                    0,
                    &source_comment("Acquisition of", self.source),
                )?;
                crate::util::sync_dir(path.parent().unwrap_or(Path::new("")));
                Ok(())
            }
        }
    }
}

/// Open the partial image, read it back (hashes) and set the writer to the saved state.
fn resume_writer(
    o: &Options,
    p: &Paths,
    rs: &ResumeState,
    hasher: &mut MultiHasher,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<Box<dyn ImageWriter>> {
    let mut done = 0u64;
    let mut pace = Pace::new();
    let mut feed = |b: &[u8]| -> io::Result<()> {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        hasher.update(b);
        done += b.len() as u64;
        if let Some(rate) = pace.due(done, done == rs.kept) {
            on(Event::Progress {
                phase: "resume".into(),
                done,
                total: rs.kept,
                bad_bytes: 0,
                level: 0,
                rate,
            });
        }
        Ok(())
    };
    let bad_state = |e: serde_json::Error| io::Error::new(io::ErrorKind::InvalidData, e);
    let r: io::Result<Box<dyn ImageWriter>> = match o.format {
        Format::E01 => serde_json::from_value::<EwfState>(rs.writer.clone())
            .map_err(bad_state)
            .and_then(|st| EwfWriter::resume(&p.first, &st, &mut feed))
            .map(|w| Box::new(w) as Box<dyn ImageWriter>),
        Format::Aff4 => serde_json::from_value::<Aff4State>(rs.writer.clone())
            .map_err(bad_state)
            .and_then(|st| Aff4Writer::resume(&p.first, &st, &mut feed))
            .map(|w| Box::new(w) as Box<dyn ImageWriter>),
        Format::Raw => Err(io::Error::other("raw is resumed via the map as a rescue")),
    };
    match r {
        Ok(w) => Ok(w),
        Err(_) if cancel.load(Ordering::Relaxed) => Err(AcquireError::Cancelled),
        Err(e) => Err(AcquireError::Input(format!(
            "Resuming not possible: {e} – the partial image is unchanged; to start over remove {} and {}",
            p.first.display(),
            resume_file(&p.base).display()
        ))),
    }
}

/// Saving an interrupted partial image (map, resume state, report).
struct Keep<'a> {
    o: &'a Options,
    p: &'a Paths,
    source: &'a SourceInfo,
    size: u64,
    media_size: u64,
    sector: u32,
    report: &'a mut Report,
    probs: &'a mut Collector,
}

impl Keep<'_> {
    /// After an interrupted run: if no resume state was kept for the partial image (it was
    /// removed), an outdated periodic checkpoint is removed as well.
    fn settle(&mut self, e: AcquireError) -> AcquireError {
        let r = &self.report.repair;
        if r.resume_file.is_none() && r.map_file.is_none() {
            drop_checkpoint(self.p);
        }
        e
    }

    /// Target full or disk gone: keep the partial image up to the last state, otherwise remove it.
    fn suspend_or_abort(
        &mut self,
        writer: Box<dyn ImageWriter>,
        e: AcquireError,
        pos: u64,
        bad: &[BadRange],
    ) -> AcquireError {
        let resumable = is_device_gone(&e) || matches!(e, AcquireError::Write { .. });
        if !(resumable && (self.o.direct_raw() || self.o.format != Format::Raw)) {
            writer.abort();
            return e;
        }
        match writer.suspend() {
            Some(s) => self.keep(s, e, pos, bad),
            None => e,
        }
    }

    /// Write the map (`<base>.map`) and for E01/AFF4 `<base>.resume.json`; the error gets
    /// the note on how to continue. `pos`: read up to here.
    fn keep(&mut self, s: Suspended, e: AcquireError, pos: u64, bad: &[BadRange]) -> AcquireError {
        let kept = if s.state.is_some() {
            s.kept.min(self.media_size)
        } else {
            s.kept.min(pos)
        };
        let in_src = kept.min(self.size);
        let bad: Vec<BadRange> = bad
            .iter()
            .filter(|r| r.0 < in_src)
            .map(|r| (r.0, r.1.min(in_src - r.0)))
            .collect();
        self.report.set_bad(&bad, self.sector);
        let map_path = suffixed(&self.p.base, ".map");
        let mut m = RescueMap::new(self.size);
        m.set(0, in_src, St::Finished);
        for (o, l) in &bad {
            m.set(*o, *l, St::Bad);
        }
        let mut resume_note = None;
        if let Some(w) = s.state {
            let rp = resume_file(&self.p.base);
            let rs = ResumeState {
                version: 1,
                tool: crate::TOOL.into(),
                format: self.o.format,
                compression: self.o.compression,
                segment_size: self.o.segment_size,
                source: self.source.path.clone(),
                source_serial: self.source.serial.clone(),
                source_size: self.size,
                media_size: self.media_size,
                kept,
                bad: bad.clone(),
                reason: e.to_string(),
                saved: iso(now_secs()),
                writer: w,
            };
            match rs.save(&rp) {
                Ok(()) => {
                    self.report.repair.resume_file = Some(rp.display().to_string());
                    resume_note = Some(rp);
                }
                Err(re) => {
                    self.probs.add(
                        Problem::new(
                            "acquire",
                            "resume-write",
                            format!("Resume state not writable: {re}"),
                        )
                        .path(rp.display().to_string()),
                    );
                    // The last periodic checkpoint still fits: the partial image reaches at
                    // least that far.
                    if ResumeState::load(&rp).is_ok_and(|old| old.kept <= kept) {
                        self.report.repair.resume_file = Some(rp.display().to_string());
                        return with_note(e, OLDER_CHECKPOINT);
                    }
                    return e;
                }
            }
        }
        let comment = source_comment("Acquisition of", self.source);
        let map_ok = match m.save(&map_path, in_src, 0, &comment) {
            Ok(()) => {
                self.report.repair.map_file = Some(map_path.display().to_string());
                true
            }
            Err(me) => {
                self.probs.add(
                    Problem::new(
                        "acquire",
                        "map-write",
                        format!("Map file not writable: {me}"),
                    )
                    .path(map_path.display().to_string()),
                );
                if resume_note.is_none() && RescueMap::load(&map_path, self.size).is_ok() {
                    // Raw: the map of the last periodic checkpoint still fits.
                    self.report.repair.map_file = Some(map_path.display().to_string());
                    return with_note(e, OLDER_CHECKPOINT);
                }
                false
            }
        };
        match resume_note {
            Some(rp) => with_note(
                e,
                &format!(
                    "{kept} bytes saved in the partial image; free up space (or move the partial image together with {} to another target) and continue with \"resume\" (--resume)",
                    rp.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
            ),
            None if map_ok => with_note(
                e,
                &format!(
                    "{kept} bytes saved; continue with \"resume\" (--resume) (map {})",
                    map_path.display()
                ),
            ),
            None => e,
        }
    }
}

/// Note when the state at the abort could not be saved, but an earlier one exists.
const OLDER_CHECKPOINT: &str = "the state at the abort could not be saved, the last periodic checkpoint was kept; continue from there with \"resume\" (--resume)";

/// Error with an addition (e.g. how to continue).
fn with_note(e: AcquireError, note: &str) -> AcquireError {
    match e {
        AcquireError::Read { offset, source } => AcquireError::Read {
            offset,
            source: io::Error::new(source.kind(), format!("{source} – {note}")),
        },
        AcquireError::Write { path, source } => AcquireError::Write {
            path,
            source: io::Error::new(source.kind(), format!("{source} – {note}")),
        },
        e => e,
    }
}

/// Source shorter than reported, dead disk: in report and error log.
fn note_limits(
    report: &mut Report,
    probs: &mut Collector,
    short_end: Option<u64>,
    size: u64,
    gave_up: Option<&str>,
) {
    if let Some(end) = short_end {
        let msg = format!(
            "The source reports {size} bytes, but delivers only {end}; bytes {end}–{} are filled with zeros and recorded as unreadable.",
            size.saturating_sub(1)
        );
        if !report.warnings.contains(&msg) {
            probs.add(Problem::new("acquire", "short-source", msg.clone()));
            report.warnings.push(msg);
        }
    }
    if let Some(reason) = gave_up {
        let msg = format!(
            "Disk given up: {reason}. Ranges not read are filled with zeros and recorded as unreadable."
        );
        if !report.warnings.contains(&msg) {
            probs.add(Problem::new("acquire", "device-dead", msg.clone()));
            report.warnings.push(msg);
        }
    }
}

/// Rescue via a raw working image with map, then hash and, if needed, conversion to the target format.
#[allow(clippy::too_many_arguments)]
fn rescue(
    o: &Options,
    p: &Paths,
    src: &mut dyn Source,
    media_size: u64,
    report: &mut Report,
    probs: &mut Collector,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
    started: i64,
) -> Result<Acquired> {
    let size = src.size();
    let direct_raw = o.direct_raw();
    let work = if direct_raw {
        p.first.clone()
    } else {
        suffixed(&p.base, ".rescue.raw")
    };
    let map_path = if direct_raw {
        suffixed(&p.base, ".map")
    } else {
        suffixed(&p.base, ".rescue.map")
    };
    if !o.resume && work.exists() && !direct_raw {
        return Err(AcquireError::Input(format!(
            "{} already exists – continue with “resume” (--resume) or remove the file",
            work.display()
        )));
    }
    let mode = match o.repair {
        Repair::Intensive => Repair::Intensive,
        _ => Repair::Rescue,
    };
    report.repair.level = report
        .repair
        .level
        .max(if mode == Repair::Intensive { 3 } else { 2 });
    report.repair.map_file = Some(map_path.display().to_string());
    if !direct_raw {
        report.repair.rescue_image = Some(work.display().to_string());
    }
    phase(on, "rescue", "Rescuing damaged areas");
    log(
        on,
        format!(
            "Rescue ({}) to {} with map {}",
            level_name(if mode == Repair::Intensive { 3 } else { 2 }),
            work.display(),
            map_path.display()
        ),
    );
    let mut params = RescueParams::for_mode(mode, o.retries, size, src.sector_size());
    params.device_wait = o.device_wait();
    params.give_up = o.give_up();
    let info = src.info().clone();
    let gave_up: bool;
    let (bad, stats_levels) = {
        let mut r = Rescuer::new(src, &work, &map_path, params, o.resume, cancel).map_err(|e| {
            AcquireError::Write {
                path: work.clone(),
                source: e,
            }
        })?;
        let mut pace = Pace::new();
        let mut last_phase = "";
        let res = r.run(&mut |pr| {
            if pr.phase != last_phase {
                last_phase = pr.phase;
                on(Event::Log {
                    message: format!(
                        "Pass {}: {}",
                        pr.pass,
                        match pr.phase {
                            "copy" => "copy (forwards, skip damaged zones)",
                            "copy-reverse" => "copy (backwards)",
                            "trim" => "trim edges of faulty blocks",
                            "scrape" => "scrape sector by sector",
                            _ => "retry unreadable sectors",
                        }
                    ),
                });
            }
            if let Some(rate) = pace.due(pr.finished, false) {
                on(Event::Progress {
                    phase: format!("rescue:{}", pr.phase),
                    done: pr.finished,
                    total: pr.size,
                    bad_bytes: pr.bad,
                    level: 2,
                    rate,
                });
            }
        });
        for l in r.log.drain(..) {
            log(on, l);
        }
        report.repair.stats.read_errors += r.stats.read_errors;
        report.repair.stats.recovered_sectors += r.stats.recovered_sectors;
        report.repair.stats.slow_blocks += r.stats.slow_blocks;
        report.repair.stats.reopens += r.stats.reopens;
        note_limits(report, probs, r.short_end, size, r.gave_up.as_deref());
        if let Some(m) = &r.map_error {
            probs.add(Problem::new("acquire", "map-write", m.clone()));
            report.warnings.push(m.clone());
        }
        res?;
        gave_up = r.gave_up.is_some();
        let lv = r.stats.levels.clone();
        (r.map.unread(), lv)
    };
    if stats_levels.iter().any(|l| l.level >= 3) {
        report.repair.level = report.repair.level.max(3);
    }
    report.repair.stats.levels.extend(stats_levels);
    // Read the working image: hash and, if needed, target format.
    let mut writer = if direct_raw {
        None
    } else {
        Some(
            make_writer(o, p, &DummySource { info: info.clone() }, media_size).map_err(|e| {
                AcquireError::Write {
                    path: p.first.clone(),
                    source: e,
                }
            })?,
        )
    };
    phase(
        on,
        if writer.is_some() { "convert" } else { "hash" },
        if writer.is_some() {
            "Writing target format"
        } else {
            "Computing hashes"
        },
    );
    let mut hasher = MultiHasher::new(o.hashes);
    let mut source_digests = None;
    let write_err = |e: io::Error| AcquireError::Write {
        path: p.first.clone(),
        source: e,
    };
    let copied: Result<()> = 'copy: {
        let mut f = match File::open(&work) {
            Ok(f) => f,
            Err(e) => break 'copy Err(e.into()),
        };
        let mut buf = vec![0u8; 4 << 20];
        let mut pos = 0u64;
        let mut pace = Pace::new();
        while pos < size {
            if cancel.load(Ordering::Relaxed) {
                break 'copy Err(AcquireError::Cancelled);
            }
            let n = (size - pos).min(buf.len() as u64) as usize;
            if let Err(e) = f.read_exact(&mut buf[..n]) {
                break 'copy Err(e.into());
            }
            hasher.update(&buf[..n]);
            if let Some(w) = writer.as_mut()
                && let Err(e) = w.write(&buf[..n])
            {
                break 'copy Err(write_err(e));
            }
            pos += n as u64;
            if let Some(rate) = pace.due(pos, pos == size) {
                on(Event::Progress {
                    phase: if writer.is_some() { "convert" } else { "hash" }.into(),
                    done: pos,
                    total: size,
                    bad_bytes: bad.iter().map(|b| b.1).sum(),
                    level: report.repair.level,
                    rate,
                });
            }
        }
        if media_size > size {
            source_digests = Some(hasher.peek());
            let pad = vec![0u8; (media_size - size) as usize];
            hasher.update(&pad);
            if let Some(w) = writer.as_mut()
                && let Err(e) = w.write(&pad)
            {
                break 'copy Err(write_err(e));
            }
        }
        Ok(())
    };
    // A half target image is not left behind; working image and map stay (resumable).
    if let Err(e) = copied {
        if let Some(w) = writer.take() {
            w.abort();
        }
        return Err(e);
    }
    let digests = hasher.finish();
    let files = match writer {
        Some(w) => {
            let files = w
                .finish(&Finish {
                    digests: &digests,
                    bad: &bad,
                    meta: &o.metadata,
                    source: &info,
                    started,
                    finished: now_secs(),
                })
                .map_err(|e| AcquireError::Write {
                    path: p.first.clone(),
                    source: e,
                })?;
            // Given up: the intermediate image stays so that the rescue can be resumed.
            if !o.keep_rescue_image && !gave_up {
                let _ = std::fs::remove_file(&work);
                report.repair.rescue_image = None;
            }
            files
        }
        None => vec![work.clone()],
    };
    Ok(Acquired {
        digests,
        source_digests,
        bad,
        files,
    })
}

/// Only for the writer when converting: returns the data of the original source.
struct DummySource {
    info: crate::source::SourceInfo,
}

impl Source for DummySource {
    fn info(&self) -> &crate::source::SourceInfo {
        &self.info
    }
    fn read_at(&mut self, _offset: u64, _buf: &mut [u8]) -> io::Result<()> {
        Err(io::Error::other("not readable"))
    }
}

/// Creates an image. Errors before the start (inputs) come as `Err`; what happens afterwards
/// (finished, failed, cancelled) is in the report (`state`, `error`), which is saved next to the
/// image.
pub fn acquire(o: &Options, on: &mut dyn FnMut(Event), cancel: &AtomicBool) -> Result<Report> {
    // The report records absolute paths (source, image files), not ones relative to wherever
    // the program happened to be started.
    let mut abs = o.clone();
    abs.source = crate::util::absolute(&o.source);
    abs.target = crate::util::absolute(&o.target);
    let o = &abs;
    effective_compression(o.format, o.compression).map_err(AcquireError::Input)?;
    // Before anything is opened or read (with `--decrypt both` also `<name>-decrypted`).
    if !o.resume {
        let c = target_conflicts(o, None);
        if !c.is_empty() {
            return Err(conflict_error(&c));
        }
    }
    let device = crate::logical::is_device(&o.source);
    if device {
        // ADR 0061: never write to the disk being acquired.
        let first = paths(o).first;
        let dir = first
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        if let Some(msg) = crate::live::target_on_source(&dir, &o.source) {
            return Err(AcquireError::Input(msg));
        }
    }
    let mut res = if o.snapshot {
        if !device {
            return Err(AcquireError::Input(
                "Shadow copy only for a volume of this computer".into(),
            ));
        }
        log(
            on,
            format!("Creating a shadow copy of {} …", o.source.display()),
        );
        let snap = crate::live::Snapshot::create(&o.source)
            .map_err(|e| AcquireError::Input(format!("Shadow copy: {e}")))?;
        log(on, format!("Shadow copy: {}", snap.device.display()));
        let mut o2 = o.clone();
        o2.source = snap.device.clone();
        o2.snapshot = false;
        // The write block would apply to the shadow copy, not the volume: not needed there.
        o2.write_block = false;
        let r = acquire_guarded(&o2, on, cancel);
        let dev = snap.device.display().to_string();
        drop(snap);
        r.map(|mut r| {
            r.live = Some(crate::live::LiveInfo::of_source(&o.source, Some(dev)));
            r
        })
    } else {
        acquire_guarded(o, on, cancel).map(|mut r| {
            if device {
                r.live = Some(crate::live::LiveInfo::of_source(&o.source, None));
            }
            r
        })
    };
    if let Ok(r) = &mut res
        && r.live.is_some()
    {
        resave(r);
    }
    res
}

fn acquire_guarded(o: &Options, on: &mut dyn FnMut(Event), cancel: &AtomicBool) -> Result<Report> {
    if !o.write_block {
        return acquire_unguarded(o, None, on, cancel);
    }
    // Set the write block before opening; if it fails, the acquisition does not start.
    let guard = crate::writeblock::protect(&o.source)
        .map_err(|e| AcquireError::Input(format!("Software write protection: {e}")))?;
    log(
        on,
        format!("Software write protection: {}", guard.info.summary()),
    );
    // Shared with the source: after every reopening the protection is checked again.
    let guard = Arc::new(std::sync::Mutex::new(guard));
    let mut res = acquire_unguarded(o, Some(&guard), on, cancel);
    let info = guard.lock().unwrap_or_else(|p| p.into_inner()).finish();
    if info.restored.is_some() {
        log(on, format!("Software write protection: {}", info.summary()));
    }
    if let Ok(r) = &mut res {
        r.write_block = Some(info.clone());
        let related: Vec<String> = r
            .related
            .iter()
            .filter_map(|x| x.report_file.clone())
            .collect();
        resave(r);
        // The decrypted image (ADR 0023) comes from the same acquisition.
        for f in related {
            let d = std::fs::read(&f)
                .ok()
                .and_then(|b| serde_json::from_slice::<Report>(&b).ok());
            if let Some(mut d) = d {
                d.write_block = Some(info.clone());
                resave(&mut d);
            }
        }
    }
    res
}

fn acquire_unguarded(
    o: &Options,
    guard: Option<&Arc<std::sync::Mutex<crate::writeblock::Guard>>>,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<Report> {
    let mut src = open_source(&o.source).map_err(|e| AcquireError::Input(e.to_string()))?;
    if let Some(g) = guard {
        src = Box::new(crate::writeblock::GuardedSource::new(src, g.clone()));
    }
    // Detect encrypted volumes (and unlock them with keys); an error here
    // does not prevent the acquisition.
    let (dev, found, scan_err) = crate::crypt::scan_source_lenient(src, &o.keys);
    if let Some(e) = &scan_err {
        log(
            on,
            format!("Search for encrypted volumes not possible: {e}"),
        );
    }
    let volumes = crate::crypt::volumes(&found);
    for v in &volumes {
        log(
            on,
            format!(
                "Encrypted: {} in {}{}",
                v.name,
                v.label,
                if v.unlocked {
                    format!(
                        " – unlocked ({})",
                        v.unlocked_with.as_deref().unwrap_or("?")
                    )
                } else if let Some(e) = &v.error {
                    format!(" – {e}")
                } else {
                    String::new()
                }
            ),
        );
    }
    if o.decrypt != crate::Decrypt::None && !volumes.iter().any(|v| v.unlocked) {
        return Err(AcquireError::Input(if volumes.is_empty() {
            "A decrypted image was requested, but the source contains no recognised encrypted volume".into()
        } else {
            "A decrypted image was requested, but no volume could be unlocked with the keys provided".into()
        }));
    }
    match o.decrypt {
        crate::Decrypt::None => {
            drop(found);
            let mut src = Arc::into_inner(dev)
                .map(crate::crypt::SourceDevice::into_inner)
                .ok_or_else(|| AcquireError::Input("The source is still in use".into()))?;
            let mut r = acquire_from(o, src.as_mut(), on, cancel)?;
            if !volumes.is_empty() {
                r.encryption = volumes;
                r.warnings.push(
                    "The source contains encrypted volumes; the image contains them encrypted."
                        .into(),
                );
                resave(&mut r);
            }
            Ok(r)
        }
        crate::Decrypt::Only => {
            let Some(mut d) = crate::crypt::decrypted_source(dev, &found) else {
                return Err(AcquireError::Input("no volume unlocked".into()));
            };
            let mut r = acquire_from(o, &mut d, on, cancel)?;
            r.encryption = volumes;
            r.decrypted = true;
            r.warnings.push(decrypted_note(&r.encryption));
            resave(&mut r);
            Ok(r)
        }
        crate::Decrypt::Both => {
            drop(found);
            let mut src = Arc::into_inner(dev)
                .map(crate::crypt::SourceDevice::into_inner)
                .ok_or_else(|| AcquireError::Input("The source is still in use".into()))?;
            let mut enc = acquire_from(o, src.as_mut(), on, cancel)?;
            drop(src);
            enc.encryption = volumes;
            if enc.state != "done" {
                resave(&mut enc);
                return Ok(enc);
            }
            // The decrypted image is created from the image just written: faster than
            // reading the source again and spares a damaged disk.
            phase(on, "decrypt", "Creating the decrypted image");
            let first = enc.image().unwrap_or_default();
            let src2 = open_source(&first).map_err(|e| AcquireError::Input(e.to_string()))?;
            let (dev2, found2) = crate::crypt::scan_source(src2, &o.keys)
                .map_err(|e| AcquireError::Input(e.to_string()))?;
            let mut o2 = o.clone();
            o2.target = decrypted_target(o);
            o2.verify_source = false;
            o2.resume = false;
            o2.repair = Repair::Off;
            o2.decrypt = crate::Decrypt::None;
            let mut dec = match crate::crypt::decrypted_source(dev2, &found2) {
                Some(mut d) => {
                    d.set_path(format!("{} (decrypted)", enc.source.path));
                    acquire_from(&o2, &mut d, on, cancel)?
                }
                None => return Err(AcquireError::Input("no volume unlocked".into())),
            };
            dec.encryption = enc.encryption.clone();
            dec.decrypted = true;
            dec.warnings.push(decrypted_note(&dec.encryption));
            let lost = enc
                .repair
                .bad_bytes
                .saturating_add(enc.repair.damaged_bytes);
            if lost > 0 {
                dec.warnings.push(format!(
                    "{lost} bytes of the source could not be read (zeros in the encrypted image, listed in its report {}). Inside a decrypted volume these places hold meaningless data in this image, not zeros.",
                    enc.report_file.as_deref().unwrap_or("-")
                ));
            }
            dec.related
                .push(crate::report::Related::of("encrypted", &enc));
            enc.related
                .push(crate::report::Related::of("decrypted", &dec));
            if dec.state != "done" {
                enc.warnings.push(format!(
                    "Decrypted image failed: {}",
                    dec.error.clone().unwrap_or_default()
                ));
            }
            resave(&mut dec);
            resave(&mut enc);
            Ok(enc)
        }
    }
}

fn decrypted_note(v: &[flown6_image::crypt::EncryptedVolume]) -> String {
    let parts: Vec<String> = v
        .iter()
        .filter(|v| v.unlocked)
        .map(|v| format!("{} ({})", v.label, v.name))
        .collect();
    format!(
        "Decrypted image: {} decrypted; everything else (partition table, other partitions) unchanged. The hashes apply to this decrypted view, not to the disk.",
        parts.join(", ")
    )
}

/// Target of the decrypted image next to the encrypted one: `<name>-decrypted`.
fn decrypted_target(o: &Options) -> PathBuf {
    let base = paths(o).base;
    let mut s = base.as_os_str().to_os_string();
    s.push("-decrypted");
    PathBuf::from(s)
}

/// Rewrite the report (after additions).
fn resave(r: &mut Report) {
    if let Some(f) = r.report_file.clone() {
        let base = f.trim_end_matches(".acquire.json").to_string();
        let _ = r.save(Path::new(&base));
    }
}

/// Like [`acquire`], but with an already opened source (tests, own sources).
pub fn acquire_from(
    o: &Options,
    src: &mut dyn Source,
    on: &mut dyn FnMut(Event),
    cancel: &AtomicBool,
) -> Result<Report> {
    let started = now_secs();
    let t0 = Instant::now();
    let p = paths(o);
    if let Some(dir) = p.first.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| {
            AcquireError::Input(format!("Destination folder {}: {e}", dir.display()))
        })?;
    }
    let same = |a: &Path| {
        std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(&o.source).ok())
            .is_some_and(|(x, y)| x == y)
    };
    if same(&p.first) {
        return Err(AcquireError::Input(
            "Destination and source are the same file".into(),
        ));
    }
    // A rescue is resumable with its map: `<name>.map` next to a raw image (the image
    // is also the working file), otherwise `<name>.rescue.map` next to the raw intermediate image. Only in the
    // first case may the target already exist; a finished E01/AFF4 is never touched.
    let direct_raw = o.direct_raw();
    let rescue_files_exist = if direct_raw {
        suffixed(&p.base, ".map").is_file()
    } else {
        suffixed(&p.base, ".rescue.map").is_file()
    };
    // Interrupted E01/AFF4 (target full, disk gone): `<name>.resume.json` (ADR 0065).
    let resume_path = resume_file(&p.base);
    let stream_resume = if o.resume
        && o.format != Format::Raw
        && !rescue_files_exist
        && resume_path.is_file()
    {
        let rs = ResumeState::load(&resume_path).map_err(|e| {
            AcquireError::Input(format!(
                "Resume state {} not readable: {e}",
                resume_path.display()
            ))
        })?;
        if rs.format != o.format {
            return Err(AcquireError::Input(format!(
                "Resume state {} belongs to a {} image, not {}",
                resume_path.display(),
                rs.format.as_str(),
                o.format.as_str()
            )));
        }
        if rs.source_size != src.size() {
            return Err(AcquireError::Input(format!(
                "Resume state {} does not match the source: it describes {} bytes, the source has {}",
                resume_path.display(),
                rs.source_size,
                src.size()
            )));
        }
        if let (Some(was), Some(now)) = (rs.source_serial.as_deref(), src.info().serial.as_deref())
            && was.trim() != now.trim()
        {
            return Err(AcquireError::Input(format!(
                "Resume state {} belongs to the disk with serial number {was}, the source has {now}",
                resume_path.display()
            )));
        }
        Some(rs)
    } else {
        None
    };
    if p.first.exists()
        && !(o.resume && ((direct_raw && rescue_files_exist) || stream_resume.is_some()))
    {
        // Images are never overwritten. With --resume but without resume state (e.g. after
        // the process was killed or the power failed) nothing can be continued.
        return Err(AcquireError::Input(if o.resume && rescue_files_exist {
            // A rescue that gave up a dead disk: image finished, map and intermediate image kept.
            format!(
                "{} is finished and is never overwritten; to continue the rescue (map {}), first move this image with all its segments to another folder – resuming then writes a new image",
                p.first.display(),
                suffixed(&p.base, ".rescue.map").display()
            )
        } else if o.resume {
            format!(
                "{} already exists, but there is no resume state for it (map or {}); it cannot be continued – choose another target or remove the partial image",
                p.first.display(),
                resume_file(&p.base).display()
            )
        } else {
            format!(
                "{} already exists – images are never overwritten; choose another target",
                p.first.display()
            )
        }));
    }
    // Neither are the report, error log, maps or further segments of another image under the
    // same base name (`A1.E01` and `A1.aff4` share `A1.acquire.json`): a start is refused.
    // Resuming continues this target's own files, but only those of the same format.
    let mut previous: Option<Report> = None;
    if o.resume {
        let json = suffixed(&p.base, ".acquire.json");
        if let Some(r) = std::fs::read(&json)
            .ok()
            .and_then(|b| serde_json::from_slice::<Report>(&b).ok())
        {
            if r.target.format != o.format.as_str() {
                return Err(AcquireError::Input(format!(
                    "{} belongs to a {} image, not {} – choose another target",
                    json.display(),
                    r.target.format,
                    o.format.as_str()
                )));
            }
            previous = Some(r);
        }
        if stream_resume.is_none() {
            let c = later_segments(o, &p, Some(src.size()));
            if !c.is_empty() {
                return Err(conflict_error(&c));
            }
        }
    } else {
        let c = conflicts_of(o, Some(src.size()));
        if !c.is_empty() {
            return Err(conflict_error(&c));
        }
    }
    // A rescue map says which ranges of which disk are already read: never continued with
    // another disk of the same size.
    let mut identity_unknown = false;
    if o.resume && rescue_files_exist {
        let map = suffixed(&p.base, if direct_raw { ".map" } else { ".rescue.map" });
        let known = |s: Option<&str>| {
            s.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let was = source_serial(&map)
            .or_else(|| known(previous.as_ref().and_then(|r| r.source.serial.as_deref())));
        match (was, known(src.info().serial.as_deref())) {
            (Some(was), Some(now)) if was != now => {
                return Err(AcquireError::Input(format!(
                    "Rescue map {} belongs to the disk with serial number {was}, the source has {now}",
                    map.display()
                )));
            }
            (Some(_), Some(_)) => {}
            _ => identity_unknown = true,
        }
    }
    // When resuming, compression and segment size of the partial image apply.
    let resumed_opts;
    let o = match &stream_resume {
        Some(rs) => {
            let mut x = o.clone();
            x.compression = rs.compression;
            x.segment_size = rs.segment_size;
            resumed_opts = x;
            &resumed_opts
        }
        None => o,
    };
    let compression =
        effective_compression(o.format, o.compression).map_err(AcquireError::Input)?;
    let size = src.size();
    if size > MAX_SOURCE {
        return Err(AcquireError::Input(format!(
            "The source reports an implausible size ({size} bytes)"
        )));
    }
    let ss = u64::from(src.sector_size());
    let media_size = if o.format == Format::E01 {
        size.div_ceil(ss) * ss
    } else {
        size
    };
    let mut report = Report {
        version: 1,
        tool: crate::TOOL.into(),
        engine_build: Some(crate::BUILD.into()),
        state: "running".into(),
        started: iso(started),
        source: src.info().clone(),
        source_size: size,
        media_size,
        metadata: o.metadata.clone(),
        host: Some(crate::report::HostInfo::collect()),
        target: Target {
            format: o.format.as_str().into(),
            // What is written, not what was asked for (`fast` → AFF4 `snappy`).
            compression: compression.as_str().into(),
            segment_size: effective_segment_size(o.format, o.segment_size),
            ..Target::default()
        },
        ..Report::default()
    };
    if let (Format::E01, Some(asked), Some(eff)) =
        (o.format, o.segment_size, report.target.segment_size)
        && asked != eff
    {
        report.warnings.push(format!(
            "Segment size {asked} bytes is below the E01 minimum; segments of {eff} bytes are written."
        ));
    }
    // An interrupted earlier run continued here: its start, host and end stay documented.
    if let Some(prev) = previous {
        report.previous_runs = prev.previous_runs.clone();
        report.previous_runs.push(crate::report::PreviousRun {
            started: prev.started.clone(),
            finished: prev.finished.clone(),
            state: prev.state.clone(),
            error: prev.error.clone(),
            host: prev.host.clone(),
            examiner: prev.metadata.examiner.clone(),
        });
    }
    if o.format == Format::Aff4 && o.segment_size.is_some_and(|s| s > 0) {
        report.warnings.push(
            "AFF4 is written as a single container; the segment size applies only to E01 and raw."
                .into(),
        );
    }
    report.repair.mode = o.repair.as_str().into();
    // Resuming joins two runs in one image: documented, with what came from the earlier run.
    if let Some(rs) = &stream_resume {
        if rs.kept > 0 {
            report.warnings.push(format!(
            "Resumed acquisition: bytes 0–{} come from the partial image of an earlier run (saved {}, {}; hashed again from the partial image, not read again from the source), the rest was read in this run.",
            rs.kept.saturating_sub(1),
            rs.saved,
            rs.reason
            ));
        }
        identity_unknown = rs.source_serial.is_none() || src.info().serial.is_none();
    } else if o.resume && rescue_files_exist {
        report.warnings.push(
            "Resumed acquisition: ranges the map marks as read come from an earlier run; only the remaining ranges were read in this run.".into(),
        );
    }
    if identity_unknown {
        report.warnings.push(
            "Resumed acquisition: the identity of the source could only be checked by its size (no serial number)."
                .into(),
        );
    }
    phase(on, "open", "Source opened");
    log(
        on,
        format!(
            "Source {} ({} bytes, sector {} bytes{})",
            report.source.path,
            size,
            ss,
            report
                .source
                .model
                .as_deref()
                .map(|m| format!(", {m}"))
                .unwrap_or_default()
        ),
    );
    if report.source.read_only == Some(false) && report.source.kind == "disk" {
        report.warnings.push(
            "The operating system reports no write protection for the source. FLOW only reads; a hardware write blocker is still recommended."
                .into(),
        );
    }
    if report.source.is_physical_disk() {
        report
            .warnings
            .push(crate::source::HIDDEN_AREAS_NOTE.into());
    }
    if size == 0 {
        report
            .warnings
            .push("The source reports size 0 – the image is empty.".into());
    }
    if media_size > size {
        report.warnings.push(format!(
            "The source is not a multiple of the sector size; the E01 was padded with {} zero bytes (the image hashes refer to the padded medium; the report also lists the hashes of the source bytes alone).",
            media_size - size
        ));
    }
    if let Some(free) = p.first.parent().and_then(free_space) {
        let need = match o.format {
            Format::Raw => size,
            _ => size / 2,
        };
        if free < need {
            report.warnings.push(format!(
                "Only {free} bytes are free at the destination; the image will probably need up to {size} bytes {}.",
                if o.format == Format::Raw { "" } else { "uncompressed" }
            ));
        }
    }
    for w in &report.warnings {
        log(on, format!("Note: {w}"));
    }
    // The report exists from the start (state `running`): a process that ends unexpectedly
    // still leaves source, case data, host and start time next to the image. A report that
    // cannot be written stops the acquisition before anything is read.
    if let Err(e) = report.save_interim(&p.base, "running") {
        return Err(AcquireError::Input(format!(
            "The report {} cannot be written: {e}",
            suffixed(&p.base, ".acquire.json").display()
        )));
    }
    let mut probs = Collector::new();
    let result = (|| -> Result<Acquired> {
        let start_rescue = (matches!(o.repair, Repair::Rescue | Repair::Intensive)
            && stream_resume.is_none())
            || (o.resume && rescue_files_exist);
        if !start_rescue
            && let Some(a) = stream(
                o,
                &p,
                src,
                media_size,
                &mut report,
                &mut probs,
                on,
                cancel,
                started,
                stream_resume.as_ref(),
            )?
        {
            return Ok(a);
        }
        rescue(
            o,
            &p,
            src,
            media_size,
            &mut report,
            &mut probs,
            on,
            cancel,
            started,
        )
    })();
    // Damage of an existing image as source (missing segments, broken chunks): the reader
    // delivers zeros there and reports it only after reading.
    let damage = src.warnings();
    for w in &damage {
        probs.add(
            Problem::new("acquire", "source-damage", w.clone()).path(report.source.path.clone()),
        );
        // What was decrypted from unreadable ranges is not zeros.
        let msg = if w.contains(crate::crypt::DAMAGE_IN_VOLUME) {
            format!("Source damaged: {w}")
        } else {
            format!("Source damaged: {w} (zeros in the image)")
        };
        log(on, msg.clone());
        report.warnings.push(msg);
    }
    let finish = |report: &mut Report, state: &str, error: Option<String>| {
        report.state = state.into();
        report.error = error;
        report.finished = iso(now_secs());
        report.duration_secs = t0.elapsed().as_secs_f64();
        // Diagnostic log (ADR 0090): state, duration and size only, never device data or paths.
        let st: &'static str = match state {
            "done" => "done",
            "failed" => "failed",
            "cancelled" => "cancelled",
            _ => "other",
        };
        flown6_log::info!(
            crate::diag::codes::FINISHED,
            state = flown6_log::tech(st),
            duration = flown6_log::tech(t0.elapsed()),
            size = flown6_log::tech(report.media_size)
        );
    };
    let acquired = match result {
        Ok(a) => a,
        Err(AcquireError::Cancelled) => {
            finish(
                &mut report,
                "cancelled",
                Some("Cancelled by the user".into()),
            );
            save_all(&mut report, &mut probs, &p.base, on);
            return Ok(report);
        }
        Err(AcquireError::Input(m)) => {
            // The report written at the start must not stay on `running`.
            probs.add(Problem::new("acquire", "input", m.clone()));
            finish(&mut report, "failed", Some(m.clone()));
            save_all(&mut report, &mut probs, &p.base, on);
            return Err(AcquireError::Input(m));
        }
        Err(e) => {
            flown6_log::report(flown6_log::Level::Error, &e);
            probs.add(Problem::new("acquire", error_kind(&e), e.to_string()));
            finish(&mut report, "failed", Some(e.to_string()));
            save_all(&mut report, &mut probs, &p.base, on);
            return Ok(report);
        }
    };
    note_bad(&mut probs, &acquired.bad, src.sector_size(), size);
    report.set_bad(&acquired.bad, src.sector_size());
    if o.format == Format::E01 {
        let (_, unlisted) = crate::ewf::error2_entries(&acquired.bad, u64::from(src.sector_size()));
        if unlisted > 0 {
            // Loud: the E01's own list is incomplete; AFF4 has no such limit.
            let w = format!(
                "{unlisted} unreadable sector(s) lie beyond sector 2^32 and cannot be listed in the E01 error2 section (32-bit format field); they are listed in this report, the error log and the map. AFF4 (--format aff4) has no such limit."
            );
            log(on, w.clone());
            report.warnings.push(w);
        }
    }
    report.repair.resume_file = None;
    // Ranges the source (damaged image) only delivered as zeros, with offsets in
    // report, error log and map (ADR 0065).
    let damaged = clip_ranges(&src.damaged_ranges(), size);
    report.set_damaged(&damaged);
    let source = report.source.clone();
    final_map(
        &p,
        &mut report,
        &mut probs,
        size,
        &acquired.bad,
        &damaged,
        &source,
    );
    report.hashes = Some(acquired.digests.clone());
    report.source_hashes = acquired.source_digests.clone();
    report.target.files = acquired
        .files
        .iter()
        .map(|f| f.display().to_string())
        .collect();
    report.target.stored_bytes = acquired
        .files
        .iter()
        .filter_map(|f| std::fs::metadata(f).ok())
        .map(|m| m.len())
        .sum::<u64>();
    log(
        on,
        format!(
            "Acquisition finished: SHA-256 {}{}",
            acquired.digests.sha256,
            if report.repair.bad_sectors > 0 {
                format!(", {} unreadable sectors", report.repair.bad_sectors)
            } else {
                String::new()
            }
        ),
    );
    // The acquisition hashes are on disk before the (possibly hours long) verification starts;
    // only then is the resume state given up.
    if let Err(e) = report.save_interim(&p.base, "verifying") {
        log(
            on,
            format!("Report {}.acquire.json not writable: {e}", p.base.display()),
        );
    }
    // Done: a resume state is settled.
    if resume_path.is_file() {
        let _ = std::fs::remove_file(&resume_path);
    }
    // Verification
    let mut verification = Verification::default();
    if o.verify {
        phase(on, "verify", "Verifying the image");
        let first = acquired
            .files
            .first()
            .cloned()
            .unwrap_or_else(|| p.first.clone());
        // Past the operating system's cache (the image was just written and is still cached),
        // with the readers of flown6-image (independent of the writers here); if the target's
        // file system does not allow uncached reads, with normal reads.
        let result = match open_uncached(&first, o.format) {
            Ok(c) => {
                verification.uncached = Some(true);
                log(on, "Image read past the operating system's file cache");
                verify_container(c, o.hashes, on, cancel)
            }
            Err(why) => {
                verification.uncached = Some(false);
                let note = format!(
                    "Verified with normal reads (the file cache may have served them): uncached reading not possible ({why})"
                );
                log(on, note.clone());
                verification.notes.push(note);
                if o.format == Format::Raw {
                    verify_raw_image(&first, o.hashes, on, cancel)
                } else {
                    verify_image(&first, o.hashes, on, cancel)
                }
            }
        };
        match result {
            Ok((d, size)) => {
                let bad = d.mismatches(&acquired.digests);
                verification.ok = Some(bad.is_empty());
                if !bad.is_empty() {
                    verification
                        .notes
                        .push(format!("Mismatch in {}", bad.join(", ")));
                }
                if size != media_size {
                    verification.ok = Some(false);
                    verification.notes.push(format!(
                        "The image holds {size} bytes, the acquisition wrote {media_size}"
                    ));
                }
                // The hashes stored in the container itself (E01 `digest`/`hash`, AFF4
                // `aff4:hash`) must be the acquisition hashes too: a reader of the image
                // alone compares against those.
                // (A raw image stores none: what looks like some is acquired content.)
                if o.format != Format::Raw
                    && let Some(st) = flown6_image::stored_hashes(&first)
                {
                    let bad = stored_mismatches(&st, &acquired.digests);
                    if !bad.is_empty() {
                        verification.ok = Some(false);
                        verification.notes.push(format!(
                            "Hashes stored in the image differ from the acquisition hashes ({})",
                            bad.join(", ")
                        ));
                    }
                }
                verification.image = Some(d);
            }
            Err(AcquireError::Cancelled) => {
                verification.cancelled = true;
                verification.notes.push("Verification cancelled".into());
            }
            Err(e) => {
                verification.ok = Some(false);
                verification.notes.push(e.to_string());
            }
        }
    }
    if o.verify_source && verification.cancelled {
        verification
            .notes
            .push("Source not read again: verification cancelled.".into());
    } else if o.verify_source {
        if report.repair.bad_sectors > 0 {
            verification
                .notes
                .push("Source not read again: it has unreadable sectors.".into());
        } else {
            phase(on, "verify-source", "Re-reading source");
            // Another disk under the same path must not be compared with the image.
            let mut failed = match src.reopen() {
                Err(e) if crate::source::is_other_medium(&e) => Some(e.to_string()),
                _ => None,
            };
            let mut h = MultiHasher::new(o.hashes);
            let mut buf = vec![0u8; 4 << 20];
            let mut pos = 0u64;
            let mut pace = Pace::new();
            while pos < size && failed.is_none() {
                if cancel.load(Ordering::Relaxed) {
                    failed = Some("cancelled".to_string());
                    break;
                }
                let n = (size - pos).min(buf.len() as u64) as usize;
                if let Err(e) = src.read_at(pos, &mut buf[..n]) {
                    failed = Some(format!("Read error at byte {pos}: {e}"));
                    break;
                }
                h.update(&buf[..n]);
                pos += n as u64;
                if let Some(rate) = pace.due(pos, pos == size) {
                    on(Event::Progress {
                        phase: "verify-source".into(),
                        done: pos,
                        total: size,
                        bad_bytes: 0,
                        level: 0,
                        rate,
                    });
                }
            }
            match failed {
                Some(f) => {
                    // Cancelled re-read: the image may be verified, but the run was not
                    // completed as requested.
                    if cancel.load(Ordering::Relaxed) {
                        verification.cancelled = true;
                    }
                    verification
                        .notes
                        .push(format!("Source not completely read again: {f}"))
                }
                None => {
                    if media_size > size {
                        h.update(&vec![0u8; (media_size - size) as usize]);
                    }
                    let d = h.finish();
                    let bad = d.mismatches(&acquired.digests);
                    if !bad.is_empty() {
                        verification.ok = Some(false);
                        verification.notes.push(format!(
                            "Source now delivers different data ({})",
                            bad.join(", ")
                        ));
                    } else if verification.ok.is_none() {
                        verification.ok = Some(true);
                    }
                    verification.source = Some(d);
                }
            }
        }
    }
    // A source image (conversion) carries the hashes of its own acquisition: the data read must
    // match them, otherwise the new image is a faithful copy of a damaged or altered source.
    if let Some(stored) = source_stored_hashes(o, src) {
        let read = acquired
            .source_digests
            .as_ref()
            .unwrap_or(&acquired.digests);
        let bad = stored_mismatches(&stored, read);
        let compared = stored_compared(&stored, read);
        if !bad.is_empty() {
            let msg = format!(
                "The data read from the source image does not match the hashes stored in it ({}): the source image is damaged or was altered",
                bad.join(", ")
            );
            log(on, msg.clone());
            verification.source_stored = Some(false);
            verification.ok = Some(false);
            verification.notes.push(msg);
        } else if compared {
            log(on, "Source image matches the hashes stored in it");
            verification.source_stored = Some(true);
        }
    }
    if verification.ok == Some(false) && !damage.is_empty() {
        verification.notes.push(format!(
            "Probable cause: the source is damaged ({} note(s), e.g. \"{}\"); unreadable parts were taken over as zeros.",
            damage.len(),
            damage[0]
        ));
    }
    report.verification = verification;
    if report.verification.ok == Some(false) {
        let msg = format!(
            "Verification failed: {}",
            report.verification.notes.join("; ")
        );
        probs.add(Problem::new("acquire", "verify", msg.clone()));
        finish(&mut report, "failed", Some(msg));
    } else {
        finish(&mut report, "done", None);
    }
    phase(on, "done", "Done");
    // A report that cannot be written does not invalidate the finished image; `report_file`
    // then stays empty and the callers report it as an error (the hashes are in the result).
    save_all(&mut report, &mut probs, &p.base, on);
    Ok(report)
}

/// Hashes stored in the source when it is an image (E01/AFF4) read as it is (not a decrypted
/// view of it).
fn source_stored_hashes(
    o: &Options,
    src: &dyn Source,
) -> Option<flown6_image::container::ewf::StoredHashes> {
    let info = src.info();
    if info.kind != "image"
        || o.decrypt == crate::Decrypt::Only
        || info.path != o.source.display().to_string()
    {
        return None;
    }
    flown6_image::stored_hashes(&o.source)
}

/// Whether at least one algorithm is present on both sides.
fn stored_compared(stored: &flown6_image::container::ewf::StoredHashes, d: &Digests) -> bool {
    (stored.md5.is_some() && d.md5.is_some())
        || (stored.sha1.is_some() && d.sha1.is_some())
        || stored.sha256.is_some()
}

/// Algorithms whose hash stored in an image (E01/AFF4) differs from `d`. Only hashes present
/// on both sides are compared (EWF stores no SHA-256; all-zero EWF values mean "not computed").
pub fn stored_mismatches(
    stored: &flown6_image::container::ewf::StoredHashes,
    d: &Digests,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    for (name, s, h) in [
        ("MD5", stored.md5.as_deref(), d.md5.as_deref()),
        ("SHA-1", stored.sha1.as_deref(), d.sha1.as_deref()),
        ("SHA-256", stored.sha256.as_deref(), Some(d.sha256.as_str())),
    ] {
        if let (Some(s), Some(h)) = (s, h)
            && !s.eq_ignore_ascii_case(h)
        {
            out.push(name);
        }
    }
    out
}

/// Truncate ranges to `[0, size)`, sort them and merge adjacent ones.
fn clip_ranges(r: &[BadRange], size: u64) -> Vec<BadRange> {
    let mut v: Vec<BadRange> = r
        .iter()
        .filter(|x| x.0 < size && x.1 > 0)
        .map(|x| (x.0, x.1.min(size - x.0)))
        .collect();
    v.sort_unstable();
    let mut out: Vec<BadRange> = Vec::with_capacity(v.len());
    for (o, l) in v {
        match out.last_mut() {
            Some(last) if last.0 + last.1 >= o => {
                last.1 = last.1.max(o + l - last.0);
            }
            _ => out.push((o, l)),
        }
    }
    out
}

/// Map after finalizing: unreadable ranges and ranges damaged in the source as `-`. After a
/// rescue its map is extended, otherwise `<base>.map` is written (raw: with "resume" the
/// unreadable ranges can be retried later). Without such ranges an
/// outdated map of an interrupted E01/AFF4 is removed.
fn final_map(
    p: &Paths,
    report: &mut Report,
    probs: &mut Collector,
    size: u64,
    bad: &[BadRange],
    damaged: &[BadRange],
    source: &SourceInfo,
) {
    let comment = format!(
        "{}\n# '-' = unreadable or damaged in the source, zeros in the image",
        source_comment("Acquisition of", source)
    );
    let path = match report.repair.map_file.clone() {
        Some(mf) => {
            if damaged.is_empty() {
                return;
            }
            let mf = PathBuf::from(mf);
            let Ok(mut m) = RescueMap::load(&mf, size) else {
                return;
            };
            for (o, l) in damaged {
                m.set(*o, *l, St::Bad);
            }
            if let Err(e) = m.save(&mf, size, 0, &comment) {
                probs.add(
                    Problem::new(
                        "acquire",
                        "map-write",
                        format!("Map file not writable: {e}"),
                    )
                    .path(mf.display().to_string()),
                );
            }
            return;
        }
        None => suffixed(&p.base, ".map"),
    };
    if bad.is_empty() && damaged.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let mut m = RescueMap::new(size);
    m.set(0, size, St::Finished);
    for (o, l) in bad.iter().chain(damaged) {
        m.set(*o, *l, St::Bad);
    }
    match m.save(&path, size, 0, &comment) {
        Ok(()) => report.repair.map_file = Some(path.display().to_string()),
        Err(e) => {
            let msg = format!("Map file {} not writable: {e}", path.display());
            probs.add(Problem::new("acquire", "map-write", msg.clone()));
            report.warnings.push(msg);
        }
    }
}

/// Append unreadable ranges with offsets as separate lines to the error log (`type`
/// `ranges`, per kind at most [`MAX_LISTED_RANGES`] ranges, plus total count and bytes).
fn append_ranges(path: &Path, report: &Report) -> io::Result<()> {
    use std::io::Write;
    let r = &report.repair;
    let mut lines = String::new();
    for (kind, ranges, total, bytes, what) in [
        (
            "bad-sector",
            &r.bad_ranges,
            r.bad_range_count.max(r.bad_ranges.len() as u64),
            r.bad_bytes,
            "unreadable, filled with zeros in the image",
        ),
        (
            "source-damage",
            &r.damaged_ranges,
            r.damaged_range_count.max(r.damaged_ranges.len() as u64),
            r.damaged_bytes,
            "damaged in the source, zeros in the image",
        ),
    ] {
        if ranges.is_empty() {
            continue;
        }
        let listed: Vec<[u64; 2]> = ranges
            .iter()
            .take(MAX_LISTED_RANGES)
            .map(|(o, l)| [*o, *l])
            .collect();
        let v = serde_json::json!({
            "type": "ranges",
            "stage": "acquire",
            "kind": kind,
            "message": format!("{total} range(s), {bytes} bytes {what} (offset, length in bytes)"),
            "total": total,
            "listed": listed.len(),
            "bytes": bytes,
            "ranges": listed,
        });
        lines.push_str(&v.to_string());
        lines.push('\n');
    }
    if lines.is_empty() {
        return Ok(());
    }
    let mut f = std::fs::OpenOptions::new().append(true).open(path)?;
    f.write_all(lines.as_bytes())
}

/// Maximum number of ranges per kind in `errors.jsonl` (all are in the map).
pub const MAX_LISTED_RANGES: usize = 1000;

/// Kind of an abort in the error log.
fn error_kind(e: &AcquireError) -> &'static str {
    match e {
        e if is_device_gone(e) => "device-gone",
        AcquireError::Read { .. } | AcquireError::Io(_) => "io",
        AcquireError::Write { .. } => "target-write",
        AcquireError::Verify(_) => "verify",
        AcquireError::Input(_) => "input",
        AcquireError::Cancelled => "cancelled",
    }
}

/// Unreadable ranges into the error log (grouped: one message per range, similar ones
/// are only counted from 20 on). The unreadable end of a source that is too short is already there
/// as `short-source`.
fn note_bad(probs: &mut Collector, bad: &[BadRange], sector: u32, size: u64) {
    let ss = u64::from(sector.max(1));
    for (o, l) in bad {
        let l = (*l).min(size.saturating_sub(*o));
        if l == 0 {
            continue;
        }
        probs.add(Problem::new(
            "acquire",
            "bad-sector",
            format!(
                "Bytes {o}–{} unreadable ({} sectors), filled with zeros",
                o + l - 1,
                l.div_ceil(ss)
            ),
        ));
    }
}

/// Writes `<base>.errors.jsonl` and the report. Errors here (target full, removed) abort
/// nothing: they are in the report or in the UI's log.
fn save_all(report: &mut Report, probs: &mut Collector, base: &Path, on: &mut dyn FnMut(Event)) {
    // What is already in the log with its own kind is not repeated as a note.
    let own = |w: &str| {
        w.starts_with("Source damaged:")
            || w.starts_with("Disk given up:")
            || w.starts_with("Map file")
            || (w.starts_with("The source reports ") && w.contains("but delivers only"))
    };
    for w in &report.warnings {
        if !own(w) {
            probs.add(Problem::new("acquire", "warning", w.clone()));
        }
    }
    let errors = suffixed(base, ".errors.jsonl");
    match probs
        .write(&errors)
        .and_then(|_| append_ranges(&errors, report))
    {
        Ok(()) => report.errors_file = Some(errors.display().to_string()),
        Err(e) => {
            let msg = format!("Error log {} not writable: {e}", errors.display());
            log(on, msg.clone());
            report.warnings.push(msg);
        }
    }
    if let Err(e) = report.save(base) {
        // No report path: the callers show this as an error instead of naming a file that
        // does not hold this result.
        report.report_file = None;
        log(
            on,
            format!("Report {}.acquire.json not writable: {e}", base.display()),
        );
        report
            .warnings
            .push(format!("The report could not be written: {e}"));
        probs.add(
            Problem::new("acquire", "report-write", e.to_string())
                .path(format!("{}.acquire.json", base.display())),
        );
        let _ = probs
            .write(&errors)
            .and_then(|_| append_ranges(&errors, report));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hashes stored in an image are compared case-insensitively and only where both sides
    /// have them; a differing one is reported by name.
    #[test]
    fn stored_hash_comparison() {
        let d = Digests {
            md5: Some("aa".repeat(16)),
            sha1: None,
            sha256: "bb".repeat(32),
        };
        let mut st = flown6_image::container::ewf::StoredHashes {
            md5: Some("AA".repeat(16)),
            sha1: Some("cc".repeat(20)),
            sha256: None,
        };
        assert!(stored_mismatches(&st, &d).is_empty());
        st.sha256 = Some("dd".repeat(32));
        st.md5 = Some("ee".repeat(16));
        assert_eq!(stored_mismatches(&st, &d), vec!["MD5", "SHA-256"]);
    }

    /// A disk with a serial number; from `gone_at` on it has vanished, `bad` is unreadable.
    struct Disk {
        info: SourceInfo,
        gone_at: u64,
        bad: std::ops::Range<u64>,
    }

    fn disk(serial: Option<&str>) -> Disk {
        Disk {
            info: SourceInfo {
                path: "disk".into(),
                kind: "disk".into(),
                size: 6 << 20,
                sector_size: 4096,
                serial: serial.map(Into::into),
                ..SourceInfo::default()
            },
            gone_at: u64::MAX,
            bad: 0..0,
        }
    }

    impl Source for Disk {
        fn info(&self) -> &SourceInfo {
            &self.info
        }
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            let end = offset + buf.len() as u64;
            if end > self.gone_at {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            if offset < self.bad.end && end > self.bad.start {
                return Err(io::Error::other("bad sector"));
            }
            buf.fill(0x5a);
            Ok(())
        }
        fn reopen(&mut self) -> io::Result<()> {
            if self.gone_at == u64::MAX {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::NotFound))
            }
        }
    }

    /// A raw image is resumed through its map: only with the same disk; without a serial number
    /// the report says that only the size was compared.
    #[test]
    fn map_resume_checks_the_disk() {
        let d = tempfile::tempdir().expect("tmp");
        let no = AtomicBool::new(false);
        let run = |name: &str, mut src: Disk, resume: bool| {
            let mut o = Options::new("disk".into(), d.path().join(name), Format::Raw);
            o.device_wait_secs = Some(0);
            o.resume = resume;
            acquire_from(&o, &mut src, &mut |_| {}, &no)
        };
        let gone = |serial| Disk {
            gone_at: 3 << 20,
            ..disk(serial)
        };
        assert_eq!(
            run("a", gone(Some("S1")), false).expect("r").state,
            "failed"
        );
        // Also after a crash without a report: the map knows the disk.
        std::fs::remove_file(d.path().join("a.acquire.json")).expect("rm");
        let before = std::fs::metadata(d.path().join("a.raw"))
            .expect("meta")
            .len();
        let e = run("a", disk(Some("S2")), true).expect_err("other disk");
        assert!(e.to_string().contains("serial number S1"), "{e}");
        let after = std::fs::metadata(d.path().join("a.raw"))
            .expect("meta")
            .len();
        assert_eq!(before, after);
        let r = run("a", disk(Some("S1")), true).expect("resumed");
        assert_eq!(r.state, "done", "{:?}", r.error);
        assert!(
            !r.warnings
                .iter()
                .any(|w| w.contains("only be checked by its size"))
        );
        run("b", gone(None), false).expect("r");
        let r = run("b", disk(Some("S1")), true).expect("resumed");
        assert_eq!(r.state, "done");
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("only be checked by its size"))
        );
    }

    /// The finished image of a rescue that gave up: resuming says what to do.
    #[test]
    fn resume_next_to_a_finished_image_explains_itself() {
        let d = tempfile::tempdir().expect("tmp");
        for f in ["a.E01", "a.rescue.map", "a.rescue.raw"] {
            std::fs::write(d.path().join(f), b"x").expect("write");
        }
        let mut o = Options::new("disk".into(), d.path().join("a"), Format::E01);
        o.resume = true;
        let no = AtomicBool::new(false);
        let e = acquire_from(&o, &mut disk(None), &mut |_| {}, &no).expect_err("refused");
        assert!(e.to_string().contains("first move this image"), "{e}");
        assert_eq!(std::fs::read(d.path().join("a.E01")).expect("read"), b"x");
    }

    /// Converting an E01 keeps its sector size and names the ranges that were unreadable when
    /// it was made; the E01 itself is not called damaged.
    #[test]
    fn conversion_keeps_sector_size_and_recorded_errors() {
        let d = tempfile::tempdir().expect("tmp");
        let no = AtomicBool::new(false);
        let mut o = Options::new("disk".into(), d.path().join("a"), Format::E01);
        o.repair = Repair::Sector;
        o.retries = Some(0);
        let mut src = Disk {
            bad: 8192..12288,
            ..disk(None)
        };
        let r = acquire_from(&o, &mut src, &mut |_| {}, &no).expect("e01");
        assert_eq!((r.state.as_str(), r.repair.bad_bytes), ("done", 4096));
        assert_eq!(r.verification.ok, Some(true));
        // Only the report of the disk says that hidden areas were not checked, not the one of
        // the conversion.
        let hidden = |r: &Report| r.text().contains(crate::source::HIDDEN_AREAS_NOTE);
        assert!(hidden(&r), "{:?}", r.warnings);
        let e01 = PathBuf::from(&r.target.files[0]);
        let r = acquire(
            &Options::new(e01, d.path().join("b"), Format::Aff4),
            &mut |_| {},
            &no,
        )
        .expect("convert");
        assert_eq!(r.state, "done", "{:?}", r.error);
        assert!(!hidden(&r), "{:?}", r.warnings);
        assert_eq!(r.source.sector_size, 4096);
        assert_eq!(r.repair.damaged_ranges, [(8192, 4096)]);
        assert!(
            r.warnings.iter().any(|w| w.contains("(error2)")),
            "{:?}",
            r.warnings
        );
    }

    /// The state at the abort cannot be saved: the older checkpoint, still valid for the
    /// partial image, stays and is named.
    #[test]
    fn failed_resume_state_keeps_the_older_checkpoint() {
        let d = tempfile::tempdir().expect("tmp");
        let o = Options::new("/dev/null".into(), d.path().join("a"), Format::E01);
        let p = paths(&o);
        let rp = resume_file(&p.base);
        let info = SourceInfo::default();
        Checkpointer::new(&o, &p, &info, 1 << 20, 1 << 20, 0)
            .write_state(
                Suspended {
                    kept: 4096,
                    state: Some(serde_json::json!({})),
                },
                &[],
            )
            .expect("checkpoint");
        // The new state cannot be written: its temporary file is a folder.
        std::fs::create_dir(rp.with_extension("json.tmp")).expect("mkdir");
        let (mut report, mut probs) = (Report::default(), Collector::new());
        let mut k = Keep {
            o: &o,
            p: &p,
            source: &info,
            size: 1 << 20,
            media_size: 1 << 20,
            sector: 512,
            report: &mut report,
            probs: &mut probs,
        };
        let full = AcquireError::Write {
            path: p.first.clone(),
            source: io::Error::other("disk full"),
        };
        let e = k.keep(
            Suspended {
                kept: 8192,
                state: Some(serde_json::json!({})),
            },
            full,
            8192,
            &[],
        );
        let e = k.settle(e);
        assert!(e.to_string().contains("last periodic checkpoint"), "{e}");
        assert_eq!(ResumeState::load(&rp).expect("kept").kept, 4096);
        assert!(report.repair.resume_file.is_some());
    }

    /// A raw image never gets the name of another container format (`x.E01` → `x.E01.raw`);
    /// its own extensions stay.
    #[test]
    fn raw_target_names() {
        let first = |t: &str, seg: Option<u64>| {
            let mut o = Options::new("/dev/null".into(), t.into(), Format::Raw);
            o.segment_size = seg;
            paths(&o).first
        };
        // Another format's extension is replaced, a raw one kept, a dotted name gets `.raw`.
        assert_eq!(first("/c/x.E01", None), PathBuf::from("/c/x.raw"));
        assert_eq!(first("/c/x.aff4", None), PathBuf::from("/c/x.raw"));
        assert_eq!(first("/c/x.dd", None), PathBuf::from("/c/x.dd"));
        assert_eq!(first("/c/x", None), PathBuf::from("/c/x.raw"));
        assert_eq!(
            first("/c/Case.2026.0815", None),
            PathBuf::from("/c/Case.2026.0815.raw")
        );
        assert_eq!(first("/c/x.E01", Some(1 << 20)), PathBuf::from("/c/x.001"));
    }
}
