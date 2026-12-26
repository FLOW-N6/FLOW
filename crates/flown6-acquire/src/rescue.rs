//! Reading damaged disks with an automatic repair level.
//!
//! **Level 0 – normal:** sequentially in large blocks.
//! **Level 1 – sector by sector** ([`StreamReader`]): a block with a read error is retried once
//! after reopening, then read in 64 KiB pieces and finally sector by sector, every
//! faulty sector several times. What stays unreadable is filled with zeros and recorded.
//! **Level 2 – rescue** ([`Rescuer`]): if errors accumulate, whole zones are unreadable or the
//! device becomes very slow, `auto` switches to the GNU ddrescue method: first copy all good data
//! and skip damaged zones with a growing step (forwards, then backwards), then
//! trim the edges of faulty blocks, scrape the rest sector by sector and retry unreadable sectors
//! in several passes of alternating direction. The state is kept in a map file;
//! an interrupted rescue can be resumed. Reading bypasses the page cache.
//! **Level 3 – intensive:** like level 2 with smaller blocks, finer skipping and more
//! retries (`--repair intensive` or automatically if much is still missing after the rescue).

use crate::map::{RescueMap, St};
use crate::source::{Source, is_other_medium};
use crate::util::{BadRange, now_ms};
use crate::{AcquireError, Repair};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A change of the repair level (for the report).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LevelChange {
    pub level: u8,
    pub name: String,
    pub reason: String,
    pub offset: u64,
    pub at_ms: i64,
}

pub fn level_name(level: u8) -> &'static str {
    match level {
        0 => "normal",
        1 => "sector by sector",
        2 => "Rescue",
        _ => "intensive",
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub read_errors: u64,
    /// Sectors that only became readable on retry.
    pub recovered_sectors: u64,
    pub slow_blocks: u64,
    pub reopens: u64,
    pub levels: Vec<LevelChange>,
}

/// Retries per sector (in addition to the first attempt) by mode.
pub fn retries_for(mode: Repair, explicit: Option<u32>) -> u32 {
    explicit.unwrap_or(match mode {
        Repair::Off => 0,
        Repair::Intensive => 8,
        _ => 3,
    })
}

fn is_gone(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound)
        || is_other_medium(e)
        || matches!(e.raw_os_error(), Some(6 | 19)) // ENXIO, ENODEV
        || (cfg!(target_os = "linux") && e.raw_os_error() == Some(123)) // ENOMEDIUM
        || (cfg!(windows) && matches!(e.raw_os_error(), Some(21 | 55 | 1167))) // not ready, removed
}

/// Reading past the end of the medium (the source reports more bytes than it delivers).
fn is_eof(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::UnexpectedEof
}

/// Default: how long to wait for a vanished device.
pub const DEVICE_WAIT: Duration = Duration::from_secs(60);
/// If a device reports "missing" this many times in a row after reopening, it counts as gone for good.
const GONE_LIMIT: u32 = 8;
/// Give up at the earliest after this many unsuccessful read attempts in a row …
pub const GIVE_UP_FAILURES: u64 = 1000;
/// … and this much time without a single range read (default).
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(3600);

/// `auto` switches to rescue as soon as this many consecutive sectors are unreadable …
const ESCALATE_RUN: u64 = 128;
/// … or a single block with read errors already takes this long.
const ESCALATE_BLOCK_TIME: Duration = Duration::from_secs(60);

/// Error "disk permanently unreachable" (kind `NotConnected`, so that callers can tell it apart
/// from ordinary read errors).
fn gone_error(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, msg)
}

/// Error text of an aborted rescue with the note on how to continue.
fn resume_hint(e: &io::Error) -> String {
    format!("{e} – the rescue can be picked up again with \"resume\" (--resume)")
}

/// Is this an abort because the disk is no longer reachable?
pub fn is_device_gone(e: &AcquireError) -> bool {
    matches!(e, AcquireError::Read { source, .. } if source.kind() == io::ErrorKind::NotConnected)
}

/// Sleeps `d`, but wakes up within 100 ms on cancellation.
fn sleep_cancellable(d: Duration, cancel: &AtomicBool) {
    let t0 = Instant::now();
    while t0.elapsed() < d && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep((d - t0.elapsed()).min(Duration::from_millis(100)));
    }
}

/// Reopen the device after it vanished, for up to `total` (at least one attempt). Cancellation by
/// the user: error of kind `Interrupted`. Another medium under the same path ends the waiting.
fn wait_reopen(
    src: &mut dyn Source,
    stats: &mut Stats,
    cancel: &AtomicBool,
    total: Duration,
) -> io::Result<()> {
    let mut waited = Duration::ZERO;
    let mut step = Duration::from_secs(1);
    let last = loop {
        let d = step.min(total.saturating_sub(waited));
        sleep_cancellable(d, cancel);
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        waited += d;
        stats.reopens += 1;
        match src.reopen() {
            Ok(()) => return Ok(()),
            Err(e) if is_other_medium(&e) => return Err(gone_error(e.to_string())),
            Err(e) if waited >= total => break e,
            Err(_) => {}
        }
        step = (step * 2).min(Duration::from_secs(30));
    };
    Err(gone_error(format!(
        "Disk no longer reachable ({last}; waited {} s)",
        waited.as_secs()
    )))
}

/// First sector from which the source only reports "end", searched in `[0, upto]` (binary; from
/// the end on everything is end). `None` if the sector at `upto` is readable or defective too.
fn find_end(src: &mut dyn Source, upto: u64, size: u64) -> Option<u64> {
    let ss = u64::from(src.sector_size());
    let mut buf = vec![0u8; ss as usize];
    let mut probe = |sector: u64| -> bool {
        let off = sector * ss;
        let n = ss.min(size.saturating_sub(off)) as usize;
        n == 0 || src.read_at(off, &mut buf[..n]).is_err_and(|e| is_eof(&e))
    };
    let (mut lo, mut hi) = (0u64, upto / ss);
    if !probe(hi) {
        return None;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if probe(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(lo * ss)
}

/// Unsuccessful read attempts in a row; decides when a dead disk is given up.
struct Failures {
    in_row: u64,
    last_ok: Instant,
    after: Duration,
}

impl Failures {
    fn new(after: Duration) -> Failures {
        Failures {
            in_row: 0,
            last_ok: Instant::now(),
            after,
        }
    }
    fn ok(&mut self) {
        self.in_row = 0;
        self.last_ok = Instant::now();
    }
    fn failed(&mut self) {
        self.in_row += 1;
    }
    fn dead(&self) -> bool {
        self.in_row >= GIVE_UP_FAILURES && self.last_ok.elapsed() >= self.after
    }
    fn reason(&self) -> String {
        format!(
            "nothing read for {} read attempts in a row ({} min)",
            self.in_row,
            self.last_ok.elapsed().as_secs() / 60
        )
    }
}

/// Result of a read in stream mode.
pub enum StreamErr {
    /// Switch to rescue (only `auto`).
    Escalate(String),
    Fatal(AcquireError),
    Cancelled,
}

/// Sequential reading with level 0/1; reports when level 2 is needed.
pub struct StreamReader<'a> {
    src: &'a mut dyn Source,
    mode: Repair,
    retries: u32,
    cancel: &'a AtomicBool,
    pub stats: Stats,
    pub bad: Vec<BadRange>,
    pub bad_bytes: u64,
    pub log: Vec<String>,
    level: u8,
    recent: VecDeque<bool>,
    /// Waiting time for a vanished device.
    device_wait: Duration,
    gone_in_row: u32,
    fails: Failures,
    /// Set as soon as the disk counts as dead: faulty pieces are then no longer
    /// retried sector by sector.
    pub gave_up: Option<String>,
    dead: bool,
    /// Readable end if the source delivers less than it reports.
    pub short_end: Option<u64>,
    /// Of that, the unreadable end (does not count as damage for the level choice).
    tail_bytes: u64,
    end_searches: u32,
}

impl<'a> StreamReader<'a> {
    pub fn new(
        src: &'a mut dyn Source,
        mode: Repair,
        retries: Option<u32>,
        cancel: &'a AtomicBool,
    ) -> StreamReader<'a> {
        StreamReader {
            src,
            mode,
            retries: retries_for(mode, retries),
            cancel,
            stats: Stats::default(),
            bad: Vec::new(),
            bad_bytes: 0,
            log: Vec::new(),
            level: 0,
            recent: VecDeque::with_capacity(64),
            device_wait: DEVICE_WAIT,
            gone_in_row: 0,
            fails: Failures::new(GIVE_UP_AFTER),
            gave_up: None,
            dead: false,
            short_end: None,
            tail_bytes: 0,
            end_searches: 0,
        }
    }

    /// Waiting time for a vanished device and time without success until giving up.
    pub fn with_limits(mut self, device_wait: Duration, give_up: Duration) -> StreamReader<'a> {
        self.device_wait = device_wait;
        self.fails = Failures::new(give_up);
        self
    }

    pub fn level(&self) -> u8 {
        self.level
    }

    fn end(&self) -> u64 {
        self.short_end.unwrap_or(self.src.size())
    }

    fn raise(&mut self, level: u8, reason: String, offset: u64) {
        if level <= self.level {
            return;
        }
        self.level = level;
        self.log.push(format!(
            "Repair level {level} ({}): {reason}",
            level_name(level)
        ));
        self.stats.levels.push(LevelChange {
            level,
            name: level_name(level).into(),
            reason,
            offset,
            at_ms: now_ms(),
        });
    }

    fn mark_bad(&mut self, off: u64, len: u64) {
        self.bad_bytes += len;
        match self.bad.last_mut() {
            Some(last) if last.0 + last.1 == off => last.1 += len,
            _ => self.bad.push((off, len)),
        }
    }

    /// A range was read (for dead time and "device missing" in a row).
    fn ok(&mut self) {
        self.fails.ok();
        self.gone_in_row = 0;
        self.dead = false;
    }

    fn failed(&mut self) {
        self.fails.failed();
        if !self.dead && self.fails.dead() {
            let reason = self.fails.reason();
            self.log.push(format!(
                "Disk delivers nothing anymore ({reason}): faulty blocks are recorded as unreadable without further retries"
            ));
            self.dead = true;
            self.gave_up.get_or_insert(reason);
        }
    }

    /// Device reports "missing": wait and reopen; too often in a row or no return: abort
    /// (the disk is gone).
    fn gone(&mut self, off: u64) -> Result<(), StreamErr> {
        self.gone_in_row += 1;
        if self.gone_in_row > GONE_LIMIT {
            return Err(StreamErr::Fatal(AcquireError::Read {
                offset: off,
                source: gone_error(format!(
                    "Disk still reports as missing after reopening {GONE_LIMIT} times"
                )),
            }));
        }
        match wait_reopen(self.src, &mut self.stats, self.cancel, self.device_wait) {
            Ok(()) => Ok(()),
            Err(_) if self.cancel.load(Ordering::Relaxed) => Err(StreamErr::Cancelled),
            Err(e) => Err(StreamErr::Fatal(AcquireError::Read {
                offset: off,
                source: e,
            })),
        }
    }

    /// After an "end" error: where does the source really end? If the end is before `off + len`,
    /// the rest counts as unreadable.
    fn check_end(&mut self, off: u64, len: u64) {
        if self.end_searches >= 8 || len == 0 {
            return;
        }
        self.end_searches += 1;
        let size = self.src.size();
        let upto = (off + len - 1).min(self.end().saturating_sub(1));
        if let Some(end) = find_end(self.src, upto, size)
            && end < self.end()
        {
            self.short_end = Some(end);
            self.log.push(format!(
                "The source delivers only {end} of {size} reported bytes; the rest counts as unreadable and is filled with zeros"
            ));
        }
    }

    fn read_retry(&mut self, off: u64, buf: &mut [u8]) -> Result<bool, StreamErr> {
        let mut attempt = 0;
        while attempt <= self.retries {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(StreamErr::Cancelled);
            }
            match self.src.read_at(off, buf) {
                Ok(()) => {
                    if attempt > 0 {
                        self.stats.recovered_sectors += 1;
                    }
                    self.ok();
                    return Ok(true);
                }
                // One retry after reopening; does not count as an attempt.
                Err(e) if is_gone(&e) => {
                    self.gone(off)?;
                    continue;
                }
                Err(_) => {
                    self.stats.read_errors += 1;
                    self.failed();
                    if self.dead {
                        break;
                    }
                    // Reopen before every retry, the last one included.
                    if attempt < self.retries {
                        self.stats.reopens += 1;
                        if let Err(e) = self.src.reopen()
                            && is_gone(&e)
                        {
                            self.gone(off)?;
                        }
                    }
                }
            }
            attempt += 1;
        }
        Ok(false)
    }

    /// Reads a block; unreadable sectors are zeros afterwards and recorded in `bad`.
    pub fn read_block(&mut self, off: u64, buf: &mut [u8]) -> Result<(), StreamErr> {
        let t0 = Instant::now();
        // Beyond the readable end: do not read anymore.
        let end = self.end();
        let len = buf.len() as u64;
        if off + len > end {
            let head = end.saturating_sub(off).min(len) as usize;
            buf[head..].fill(0);
            let tail = len - head as u64;
            self.tail_bytes += tail;
            self.mark_bad(off + head as u64, tail);
            if head > 0 {
                return self.read_block(off, &mut buf[..head]);
            }
            return Ok(());
        }
        let mut first = self.src.read_at(off, buf);
        // Device briefly gone (USB reset): wait, reopen and read the block once more.
        while let Err(e) = &first
            && is_gone(e)
            && self.mode != Repair::Off
        {
            self.gone(off)?;
            first = self.src.read_at(off, buf);
        }
        let err = match first {
            Ok(()) => {
                self.ok();
                self.after_block(off, false, t0.elapsed())?;
                return Ok(());
            }
            Err(e) => e,
        };
        if self.mode == Repair::Off {
            return Err(StreamErr::Fatal(AcquireError::Read {
                offset: off,
                source: err,
            }));
        }
        if is_eof(&err) {
            self.check_end(off, len);
            if self.end() < off + len {
                return self.read_block(off, buf);
            }
        }
        self.stats.read_errors += 1;
        self.failed();
        self.raise(1, format!("Read error at byte {off}: {err}"), off);
        // Dead disk: record the whole block as unreadable, without retries.
        if self.dead {
            buf.fill(0);
            self.mark_bad(off, len);
            return Ok(());
        }
        // Retry once in full (transient errors, USB reset). A pulled disk
        // often reports only I/O errors; only reopening shows that it is gone: then wait or
        // abort (resumable) instead of recording it sector by sector as unreadable.
        if let Err(e) = self.src.reopen()
            && is_gone(&e)
        {
            self.gone(off)?;
        }
        if self.src.read_at(off, buf).is_ok() {
            self.ok();
            self.log
                .push(format!("Block at {off} read on second attempt"));
            self.after_block(off, true, t0.elapsed())?;
            return Ok(());
        }
        let ss = self.src.sector_size() as usize;
        let piece = (64 << 10).max(ss);
        let mut run = 0u64;
        let mut longest = 0u64;
        let mut p = 0usize;
        while p < buf.len() {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(StreamErr::Cancelled);
            }
            let n = piece.min(buf.len() - p);
            let o = off + p as u64;
            if self.src.read_at(o, &mut buf[p..p + n]).is_ok() {
                self.ok();
                run = 0;
                p += n;
                continue;
            }
            // Dead disk: record the whole piece as unreadable, not sector by sector.
            if self.dead {
                self.failed();
                buf[p..p + n].fill(0);
                self.mark_bad(o, n as u64);
                run += n.div_ceil(ss) as u64;
                longest = longest.max(run);
                p += n;
                continue;
            }
            // Sector by sector.
            let mut q = p;
            while q < p + n {
                let m = ss.min(p + n - q);
                let so = off + q as u64;
                if self.read_retry(so, &mut buf[q..q + m])? {
                    run = 0;
                } else {
                    buf[q..q + m].fill(0);
                    self.mark_bad(so, m as u64);
                    run += 1;
                    longest = longest.max(run);
                }
                q += m;
                // `auto`: do not scrape a damaged zone to the end first – with a disk
                // that needs seconds per error that would be hours per block –, but
                // switch right away to rescue, which skips such zones first.
                if self.mode == Repair::Auto {
                    if run >= ESCALATE_RUN {
                        return Err(StreamErr::Escalate(format!(
                            "contiguous damaged zone ({run} sectors) at byte {off}"
                        )));
                    }
                    if t0.elapsed() > ESCALATE_BLOCK_TIME {
                        return Err(StreamErr::Escalate(format!(
                            "block at byte {off} already takes {} s",
                            t0.elapsed().as_secs()
                        )));
                    }
                }
            }
            p += n;
        }
        if self.mode == Repair::Auto {
            let bad_sectors = (self.bad_bytes - self.tail_bytes) / ss as u64;
            if longest >= ESCALATE_RUN {
                return Err(StreamErr::Escalate(format!(
                    "contiguous damaged zone ({longest} sectors) at byte {off}"
                )));
            }
            if bad_sectors >= 1024 {
                return Err(StreamErr::Escalate(format!(
                    "already {bad_sectors} unreadable sectors"
                )));
            }
        }
        self.after_block(off, true, t0.elapsed())
    }

    fn after_block(&mut self, off: u64, error: bool, took: Duration) -> Result<(), StreamErr> {
        if self.recent.len() == 64 {
            self.recent.pop_front();
        }
        self.recent.push_back(error);
        if took > Duration::from_secs(2) {
            self.stats.slow_blocks += 1;
        }
        if self.mode != Repair::Auto {
            return Ok(());
        }
        let errors = self.recent.iter().filter(|e| **e).count();
        if errors > 8 {
            return Err(StreamErr::Escalate(format!(
                "{errors} faulty blocks among the last 64 (at byte {off})"
            )));
        }
        if took > Duration::from_secs(15) || self.stats.slow_blocks > 20 {
            return Err(StreamErr::Escalate(format!(
                "Disk reads very slowly ({} slow blocks, last {:.0} s at byte {off})",
                self.stats.slow_blocks,
                took.as_secs_f64()
            )));
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ Rescue with map

/// Progress of the rescue.
#[derive(Debug, Clone, Copy)]
pub struct RescueProgress {
    pub pass: u32,
    pub phase: &'static str,
    pub pos: u64,
    pub finished: u64,
    pub bad: u64,
    pub size: u64,
}

pub struct RescueParams {
    pub mode: Repair,
    pub retries: u32,
    pub block: u64,
    pub skip_initial: u64,
    pub skip_max: u64,
    /// Waiting time for a vanished device.
    pub device_wait: Duration,
    /// Time without a range read (with at least [`GIVE_UP_FAILURES`] failed attempts in
    /// a row) after which the rescue ends; the rest stays open in the map (resumable).
    pub give_up: Duration,
}

impl RescueParams {
    pub fn for_mode(mode: Repair, retries: Option<u32>, size: u64, sector: u32) -> RescueParams {
        let ss = u64::from(sector.max(1));
        let intensive = mode == Repair::Intensive;
        let align = |v: u64| (v / ss).max(1) * ss;
        RescueParams {
            mode,
            retries: retries_for(mode, retries),
            block: align(if intensive { 64 << 10 } else { 1 << 20 }),
            skip_initial: align(if intensive { 4 << 10 } else { 64 << 10 }),
            skip_max: align((size / 100).clamp(1 << 20, 1 << 30)),
            device_wait: DEVICE_WAIT,
            give_up: GIVE_UP_AFTER,
        }
    }
}

pub struct Rescuer<'a> {
    src: &'a mut dyn Source,
    pub map: RescueMap,
    out: File,
    work: PathBuf,
    map_path: PathBuf,
    params: RescueParams,
    cancel: &'a AtomicBool,
    pub stats: Stats,
    pub log: Vec<String>,
    pass: u32,
    last_save: Instant,
    last_report: Option<Instant>,
    buf: Vec<u8>,
    /// Readable end (source size, smaller if the source delivers less than it reports).
    end: u64,
    end_searches: u32,
    gone_in_row: u32,
    fails: Failures,
    /// Reason if the rescue gave up a dead disk.
    pub gave_up: Option<String>,
    /// Set if the source only delivers up to here.
    pub short_end: Option<u64>,
    /// First error while writing the map (the rescue goes on, but may not be
    /// resumable).
    pub map_error: Option<String>,
}

#[cfg(unix)]
fn write_at(f: &File, off: u64, data: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(data, off)
}

#[cfg(windows)]
fn write_at(f: &File, mut off: u64, mut data: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = f.seek_write(data, off)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "nothing written"));
        }
        off += n as u64;
        data = &data[n..];
    }
    Ok(())
}

impl<'a> Rescuer<'a> {
    /// `work`: raw working file (brought to media size, gaps stay zeros);
    /// `map_path`: map file. With `resume` both are reused.
    pub fn new(
        src: &'a mut dyn Source,
        work: &Path,
        map_path: &Path,
        params: RescueParams,
        resume: bool,
        cancel: &'a AtomicBool,
    ) -> io::Result<Rescuer<'a>> {
        let size = src.size();
        let (out, map) = if resume && work.is_file() && map_path.is_file() {
            let out = File::options().read(true).write(true).open(work)?;
            let map = RescueMap::load(map_path, size)?;
            // A truncated working file (copied incompletely, target full) would otherwise be
            // extended with zeros that the map calls read.
            let have = out.metadata()?.len();
            let need = map.ranges(St::Finished).last().map_or(0, |r| r.0 + r.1);
            if have < need {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Resuming not possible: {} holds {have} bytes, but the map {} marks data up to byte {need} as read – the partial image is incomplete",
                        work.display(),
                        map_path.display()
                    ),
                ));
            }
            (out, map)
        } else {
            let out = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(work)?;
            (out, RescueMap::new(size))
        };
        out.set_len(size)?;
        src.set_direct(true);
        let fails = Failures::new(params.give_up);
        Ok(Rescuer {
            src,
            map,
            out,
            work: work.to_path_buf(),
            map_path: map_path.to_path_buf(),
            params,
            cancel,
            stats: Stats::default(),
            log: Vec::new(),
            pass: 0,
            last_save: Instant::now(),
            last_report: None,
            buf: Vec::new(),
            end: size,
            end_searches: 0,
            gone_in_row: 0,
            fails,
            gave_up: None,
            short_end: None,
            map_error: None,
        })
    }

    fn save(&mut self, pos: u64) {
        // The map must never show more as read than is safely in the working file: after
        // a crash or power failure, resuming would otherwise leave zeros as "read" in the
        // image. So first make the data durable, then write the map.
        if let Err(e) = self.out.sync_data() {
            if self.map_error.is_none() {
                let msg = format!(
                    "Map file {} not updated: working file {} cannot be made durable ({e}) – resumable only up to the last saved state",
                    self.map_path.display(),
                    self.work.display()
                );
                self.log.push(msg.clone());
                self.map_error = Some(msg);
            }
            self.last_save = Instant::now();
            return;
        }
        if let Err(e) = self.map.save(
            &self.map_path,
            pos,
            self.pass,
            &crate::map::source_comment("Rescue of", self.src.info()),
        ) && self.map_error.is_none()
        {
            let msg = format!(
                "Map file {} not writable: {e} – the rescue goes on, but is only resumable up to the last saved state",
                self.map_path.display()
            );
            self.log.push(msg.clone());
            self.map_error = Some(msg);
        }
        self.last_save = Instant::now();
    }

    fn checkpoint(&mut self, pos: u64) -> Result<(), AcquireError> {
        if self.last_save.elapsed() > Duration::from_secs(30) {
            self.save(pos);
        }
        if self.cancel.load(Ordering::Relaxed) {
            self.save(pos);
            return Err(AcquireError::Cancelled);
        }
        Ok(())
    }

    /// Set the state, but never beyond the readable end (that stays unreadable).
    fn mark(&mut self, start: u64, len: u64, st: St) {
        let end = start.saturating_add(len).min(self.end);
        if end > start {
            self.map.set(start, end - start, st);
        }
    }

    /// Ranges with state `st`, truncated to the readable end.
    fn areas(&self, st: St) -> Vec<(u64, u64)> {
        self.map
            .ranges(st)
            .into_iter()
            .filter(|(s, _)| *s < self.end)
            .map(|(s, l)| (s, l.min(self.end - s)))
            .collect()
    }

    /// After an "end" error at `[off, off+len)`: search the real end; the rest is
    /// recorded as unreadable and no longer read.
    fn check_end(&mut self, off: u64, len: u64) {
        if self.end_searches >= 8 || len == 0 {
            return;
        }
        self.end_searches += 1;
        let size = self.map.size();
        let upto = (off + len - 1).min(self.end.saturating_sub(1));
        if let Some(end) = find_end(self.src, upto, size)
            && end < self.end
        {
            self.end = end;
            self.short_end = Some(end);
            self.map.set(end, size - end, St::Bad);
            self.log.push(format!(
                "The source delivers only {end} of {size} reported bytes; the rest counts as unreadable"
            ));
        }
    }

    /// After several read errors in a row (4, 8, 16, …): can the device still be opened? Without
    /// this probe the rescue would scrape a pulled disk sector by sector until
    /// it gives up after [`GIVE_UP_AFTER`].
    fn vanished(&mut self) -> bool {
        let n = self.fails.in_row + 1;
        n >= 4 && n.is_power_of_two() && self.src.reopen().is_err_and(|e| is_gone(&e))
    }

    /// Reads `[off, off+len)`; Ok(true) = read and written. Beyond the readable end
    /// nothing is read.
    fn try_read(&mut self, off: u64, len: u64) -> Result<(bool, Duration), AcquireError> {
        if off >= self.end {
            return Ok((false, Duration::ZERO));
        }
        let len = len.min(self.end - off);
        let n = len as usize;
        if self.buf.len() < n {
            self.buf.resize(n, 0);
        }
        let mut buf = std::mem::take(&mut self.buf);
        let mut reopened = false;
        let res = loop {
            let t0 = Instant::now();
            let r = self.src.read_at(off, &mut buf[..n]);
            let took = t0.elapsed();
            match r {
                Ok(()) => {
                    self.fails.ok();
                    self.gone_in_row = 0;
                    break write_at(&self.out, off, &buf[..n])
                        .map(|()| (true, took))
                        .map_err(|e| AcquireError::Write {
                            path: self.work.clone(),
                            source: e,
                        });
                }
                // Device vanished: wait for reopening and retry once. If it then reports
                // the range as missing again, that is a read error like any other
                // (later passes try it again) – otherwise the rescue would hang here.
                // If that happens too often in a row, the disk is gone: abort, resumable.
                // A pulled disk often reports only I/O errors; only reopening
                // shows that it is gone (`vanished`).
                Err(e) if !reopened && (is_gone(&e) || (!is_eof(&e) && self.vanished())) => {
                    self.save(off);
                    let gone = if self.gone_in_row >= GONE_LIMIT {
                        Err(gone_error(format!(
                            "Disk still reports as missing after reopening {GONE_LIMIT} times"
                        )))
                    } else {
                        wait_reopen(
                            self.src,
                            &mut self.stats,
                            self.cancel,
                            self.params.device_wait,
                        )
                    };
                    if let Err(e) = gone {
                        if self.cancel.load(Ordering::Relaxed) {
                            break Err(AcquireError::Cancelled);
                        }
                        break Err(AcquireError::Read {
                            offset: off,
                            source: io::Error::new(e.kind(), resume_hint(&e)),
                        });
                    }
                    reopened = true;
                }
                Err(e) => {
                    if is_gone(&e) {
                        self.gone_in_row += 1;
                    }
                    self.stats.read_errors += 1;
                    self.fails.failed();
                    if is_eof(&e) {
                        self.check_end(off, len);
                    }
                    if self.gave_up.is_none() && self.fails.dead() {
                        let reason = self.fails.reason();
                        self.log.push(format!(
                            "Rescue ended: disk delivers nothing anymore ({reason}); open ranges stay in the map and count as unreadable"
                        ));
                        self.gave_up = Some(reason);
                    }
                    break Ok((false, took));
                }
            }
        };
        self.buf = buf;
        res
    }

    fn report(&mut self, phase: &'static str, pos: u64, on: &mut dyn FnMut(RescueProgress)) {
        // The sums cost O(ranges): not after every sector.
        if self
            .last_report
            .is_some_and(|t| t.elapsed() < Duration::from_millis(200))
        {
            return;
        }
        self.last_report = Some(Instant::now());
        on(RescueProgress {
            pass: self.pass,
            phase,
            pos,
            finished: self.map.bytes(St::Finished),
            bad: self.map.bytes(St::Bad),
            size: self.map.size(),
        });
    }

    /// Copy pass over untried ranges.
    fn copy_pass(
        &mut self,
        forward: bool,
        skipping: bool,
        on: &mut dyn FnMut(RescueProgress),
    ) -> Result<(), AcquireError> {
        self.pass += 1;
        let ss = u64::from(self.src.sector_size());
        let mut areas = self.areas(St::NonTried);
        if !forward {
            areas.reverse();
        }
        let block = self.params.block;
        let mut skip = self.params.skip_initial;
        'areas: for (start, len) in areas {
            let end = start + len;
            let mut pos = if forward { start } else { end };
            loop {
                let (s, e) = if forward {
                    if pos >= end.min(self.end) {
                        break;
                    }
                    // align to block boundaries
                    let e = ((pos / block + 1) * block).min(end);
                    (pos, e)
                } else {
                    if pos <= start {
                        break;
                    }
                    let s = (pos.saturating_sub(1) / block * block).max(start);
                    (s, pos)
                };
                // read only what is still untried (earlier passes may have done parts)
                let (ok, took) = self.try_read(s, e - s)?;
                if ok {
                    self.mark(s, e - s, St::Finished);
                    skip = self.params.skip_initial;
                } else {
                    self.mark(s, e - s, St::NonTrimmed);
                }
                pos = if forward { e } else { s };
                let slow = took > Duration::from_secs(5);
                if slow {
                    self.stats.slow_blocks += 1;
                }
                if skipping && (!ok || slow) {
                    // Skip the zone, step grows on consecutive errors.
                    let step = (skip / ss).max(1) * ss;
                    pos = if forward {
                        (pos + step).min(end)
                    } else {
                        pos.saturating_sub(step).max(start)
                    };
                    skip = (skip * 2).min(self.params.skip_max);
                }
                self.report(if forward { "copy" } else { "copy-reverse" }, pos, on);
                self.checkpoint(pos)?;
                if self.gave_up.is_some() {
                    break 'areas;
                }
            }
        }
        self.save(0);
        Ok(())
    }

    /// Read the edges of faulty blocks sector by sector.
    fn trim_pass(&mut self, on: &mut dyn FnMut(RescueProgress)) -> Result<(), AcquireError> {
        self.pass += 1;
        let ss = u64::from(self.src.sector_size());
        for (start, len) in self.areas(St::NonTrimmed) {
            let end = start + len;
            let mut lo = start;
            while lo < end {
                let n = ss.min(end - lo);
                let (ok, _) = self.try_read(lo, n)?;
                if !ok {
                    self.mark(lo, n, St::Bad);
                    lo += n;
                    break;
                }
                self.mark(lo, n, St::Finished);
                lo += n;
                self.checkpoint(lo)?;
            }
            let mut hi = end.min(self.end).max(lo);
            while hi > lo {
                let s = hi.saturating_sub(ss).max(lo);
                let (ok, _) = self.try_read(s, hi - s)?;
                if !ok {
                    self.mark(s, hi - s, St::Bad);
                    hi = s;
                    break;
                }
                self.mark(s, hi - s, St::Finished);
                hi = s;
                self.checkpoint(hi)?;
            }
            if hi > lo {
                self.mark(lo, hi - lo, St::NonScraped);
            }
            self.report("trim", end, on);
            self.checkpoint(end)?;
            if self.gave_up.is_some() {
                break;
            }
        }
        self.save(0);
        Ok(())
    }

    /// Read the rest of faulty blocks sector by sector.
    fn scrape_pass(&mut self, on: &mut dyn FnMut(RescueProgress)) -> Result<(), AcquireError> {
        self.pass += 1;
        let ss = u64::from(self.src.sector_size());
        'areas: for (start, len) in self.areas(St::NonScraped) {
            let mut p = start;
            while p < (start + len).min(self.end) {
                let n = ss.min(start + len - p);
                let (ok, _) = self.try_read(p, n)?;
                self.mark(p, n, if ok { St::Finished } else { St::Bad });
                p += n;
                self.report("scrape", p, on);
                self.checkpoint(p)?;
                if self.gave_up.is_some() {
                    break 'areas;
                }
            }
        }
        self.save(0);
        Ok(())
    }

    /// Retry unreadable sectors, alternating direction.
    fn retry_pass(
        &mut self,
        forward: bool,
        on: &mut dyn FnMut(RescueProgress),
    ) -> Result<(), AcquireError> {
        self.pass += 1;
        let ss = u64::from(self.src.sector_size());
        let mut areas = self.areas(St::Bad);
        if !forward {
            areas.reverse();
        }
        if let Err(e) = self.src.reopen()
            && is_other_medium(&e)
        {
            return Err(AcquireError::Read {
                offset: areas.first().map_or(0, |a| a.0),
                source: gone_error(resume_hint(&e)),
            });
        }
        'areas: for (start, len) in areas {
            // No list of all sectors: a large unreadable range would be billions of entries.
            let count = len.div_ceil(ss);
            for i in 0..count {
                let index = if forward { i } else { count - 1 - i };
                let p = start + index * ss;
                if p >= self.end {
                    // The end has only just become known: nothing more beyond it.
                    if forward {
                        break;
                    }
                    continue;
                }
                let n = ss.min(start + len - p);
                let (ok, _) = self.try_read(p, n)?;
                if ok {
                    self.mark(p, n, St::Finished);
                    self.stats.recovered_sectors += 1;
                }
                self.report("retry", p, on);
                self.checkpoint(p)?;
                if self.gave_up.is_some() {
                    break 'areas;
                }
            }
        }
        self.save(0);
        Ok(())
    }

    fn raise(&mut self, level: u8, reason: String) {
        self.log.push(format!(
            "Repair level {level} ({}): {reason}",
            level_name(level)
        ));
        self.stats.levels.push(LevelChange {
            level,
            name: level_name(level).into(),
            reason,
            offset: 0,
            at_ms: now_ms(),
        });
    }

    /// All passes. Afterwards the data is in the working file; `map` says what is missing. On
    /// an error (device gone, target full) the map is saved: resumable.
    pub fn run(&mut self, on: &mut dyn FnMut(RescueProgress)) -> Result<(), AcquireError> {
        let r = self.passes(on);
        if r.is_err() {
            self.save(0);
        }
        r
    }

    fn passes(&mut self, on: &mut dyn FnMut(RescueProgress)) -> Result<(), AcquireError> {
        self.copy_pass(true, true, on)?;
        if self.gave_up.is_none() && !self.areas(St::NonTried).is_empty() {
            self.log.push("Reverse pass over skipped zones".into());
            self.copy_pass(false, true, on)?;
        }
        if self.gave_up.is_none() && !self.areas(St::NonTried).is_empty() {
            self.copy_pass(true, false, on)?;
        }
        if self.gave_up.is_none() {
            self.trim_pass(on)?;
        }
        if self.gave_up.is_none() {
            self.scrape_pass(on)?;
        }
        let mut retries = self.params.retries;
        // Much unreadable after the rescue: automatically retry more intensively (without the
        // unreadable end of a source that delivers less than it reports).
        let ss = u64::from(self.src.sector_size());
        let bad_sectors: u64 = self.areas(St::Bad).iter().map(|a| a.1).sum::<u64>() / ss;
        if self.gave_up.is_none() && self.params.mode != Repair::Intensive && bad_sectors > 4096 {
            retries = retries.max(8);
            self.raise(
                3,
                format!("after the rescue still {bad_sectors} unreadable sectors"),
            );
        }
        for i in 0..retries {
            if self.gave_up.is_some() || self.areas(St::Bad).is_empty() {
                break;
            }
            self.retry_pass(i % 2 == 0, on)?;
        }
        self.out.sync_all().map_err(|e| AcquireError::Write {
            path: self.work.clone(),
            source: e,
        })?;
        self.save(self.map.size());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::SourceInfo;

    /// Every read fails; counts the attempts.
    struct Failing {
        info: SourceInfo,
        reads: u64,
        reopens: u64,
    }

    impl Source for Failing {
        fn info(&self) -> &SourceInfo {
            &self.info
        }
        fn read_at(&mut self, _offset: u64, _buf: &mut [u8]) -> io::Result<()> {
            self.reads += 1;
            Err(io::Error::other("I/O error (simulated)"))
        }
        fn reopen(&mut self) -> io::Result<()> {
            self.reopens += 1;
            Ok(())
        }
    }

    /// Every retry of a sector starts on a freshly opened device, the last one too.
    #[test]
    fn every_retry_reopens_the_device() {
        let mut src = Failing {
            info: SourceInfo {
                size: 1 << 20,
                sector_size: 512,
                ..SourceInfo::default()
            },
            reads: 0,
            reopens: 0,
        };
        let cancel = AtomicBool::new(false);
        let mut buf = vec![0u8; 512];
        let mut r = StreamReader::new(&mut src, Repair::Sector, Some(3), &cancel);
        assert!(matches!(r.read_retry(0, &mut buf), Ok(false)));
        let reopens = r.stats.reopens;
        drop(r);
        // One read plus three retries, each retry after a reopen.
        assert_eq!(src.reads, 4);
        assert_eq!(src.reopens, 3);
        assert_eq!(reopens, 3);
    }

    /// Reopening finds another disk under the same path: stream and rescue stop at once
    /// (resumable), instead of waiting or mixing two disks.
    struct Swapped(SourceInfo);

    impl Source for Swapped {
        fn info(&self) -> &SourceInfo {
            &self.0
        }
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            if offset + buf.len() as u64 <= 4096 {
                buf.fill(7);
                return Ok(());
            }
            Err(io::Error::other("I/O error (simulated)"))
        }
        fn reopen(&mut self) -> io::Result<()> {
            Err(crate::source::other_medium("another medium".into()))
        }
    }

    #[test]
    fn another_disk_after_reopening_ends_the_reading() {
        let mut src = Swapped(SourceInfo {
            size: 1 << 20,
            sector_size: 512,
            ..SourceInfo::default()
        });
        let cancel = AtomicBool::new(false);
        let t0 = Instant::now();
        {
            let mut buf = vec![0u8; 64 << 10];
            let mut r = StreamReader::new(&mut src, Repair::Auto, None, &cancel);
            match r.read_block(4096, &mut buf) {
                Err(StreamErr::Fatal(e)) => {
                    assert!(is_device_gone(&e), "{e}");
                    assert!(e.to_string().contains("another medium"), "{e}");
                }
                _ => panic!("not stopped"),
            }
        }
        let dir = tempfile::tempdir().expect("tmp");
        let (work, map) = (dir.path().join("w.raw"), dir.path().join("w.map"));
        let params = RescueParams::for_mode(Repair::Rescue, None, 1 << 20, 512);
        let mut r = Rescuer::new(&mut src, &work, &map, params, false, &cancel).expect("new");
        let e = r.run(&mut |_| {}).expect_err("stopped");
        assert!(is_device_gone(&e), "{e}");
        drop(r);
        assert!(map.is_file());
        assert!(t0.elapsed() < Duration::from_secs(30));
    }

    /// The working file is shorter than the map says: no resume with zeros as "read".
    #[test]
    fn resume_refuses_a_truncated_working_file() {
        let mut src = Swapped(SourceInfo {
            size: 1 << 20,
            sector_size: 512,
            ..SourceInfo::default()
        });
        let cancel = AtomicBool::new(false);
        let dir = tempfile::tempdir().expect("tmp");
        let (work, map) = (dir.path().join("w.raw"), dir.path().join("w.map"));
        let mut m = RescueMap::new(1 << 20);
        m.set(0, 8192, St::Finished);
        m.save(&map, 0, 1, "test").expect("map");
        let params = || RescueParams::for_mode(Repair::Rescue, None, 1 << 20, 512);
        std::fs::write(&work, vec![1u8; 4096]).expect("write");
        assert!(Rescuer::new(&mut src, &work, &map, params(), true, &cancel).is_err());
        assert_eq!(std::fs::metadata(&work).expect("meta").len(), 4096);
        std::fs::write(&work, vec![1u8; 8192]).expect("write");
        assert!(Rescuer::new(&mut src, &work, &map, params(), true, &cancel).is_ok());
    }

    /// `auto` does not scrape a damaged zone to the block end first (2048 sectors times
    /// retries), but switches to rescue after [`ESCALATE_RUN`] sectors.
    #[test]
    fn auto_escalates_inside_a_bad_block() {
        let mut src = Failing {
            info: SourceInfo {
                size: 8 << 20,
                sector_size: 512,
                ..SourceInfo::default()
            },
            reads: 0,
            reopens: 0,
        };
        let cancel = AtomicBool::new(false);
        let mut buf = vec![0u8; 1 << 20];
        let mut r = StreamReader::new(&mut src, Repair::Auto, None, &cancel);
        let res = r.read_block(0, &mut buf);
        assert!(matches!(res, Err(StreamErr::Escalate(_))));
        drop(r);
        // Block, retry, one 64 KiB piece, then 128 sectors with 1 + 3 attempts each.
        assert!(
            src.reads <= 3 + ESCALATE_RUN * 4,
            "{} read attempts",
            src.reads
        );
    }
}
