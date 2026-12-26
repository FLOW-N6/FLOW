//! Raw CD/DVD formats as a block device (ADR 0026): `.cue`+`.bin`, `.bin`/`.img`/`.mdf` without
//! description (detected by the sync pattern), Nero `.nrg`, Alcohol `.mds`+`.mdf`, DiscJuggler `.cdi`
//! and CloneCD `.ccd`+`.img`(+`.sub`).
//!
//! The device shows the 2048-byte user data of every data track at its **absolute** address
//! (LBA × 2048); gaps (pregaps, lead-out/lead-in between sessions) and audio tracks read
//! as zeros. This makes ISO 9660/UDF with absolute LBAs work on
//! multisession media too; [`BlockDevice::session_starts`] returns the first data LBA
//! of each session.
//!
//! Sector formats (ECMA-130 "Yellow Book", CD-ROM XA): 2048 (user data only), 2336 (Mode 2 without
//! sync/header, user data from 8 after the XA subheader), 2352 (raw: sync `00 FF×10 00`, header
//! with address and mode byte; Mode 1 from 16, Mode 2 Form 1 from 24), 2368/2448 (raw with 16 or
//! 96 bytes of subchannel at the end of the sector). For raw sectors the mode byte of each sector decides
//! (Mode 0 = zeros); if the sync pattern is missing, the mode given in the description applies.
//! Mode 2 Form 2 sectors return the first 2048 bytes from 24. EDC/ECC is not checked,
//! scrambled data (CloneCD `DataTracksScrambled=1`) is rejected.
//!
//! Audio tracks are not read (zeros); an image without any data track is rejected with
//! "audio CD without data track".
//!
//! Format sources (public): CDRWIN cue sheet description (commands FILE/TRACK/INDEX/
//! PREGAP/POSTGAP, REM SESSION/LEAD-OUT/LEAD-IN following the Redump convention), ECMA-130 (sector layout,
//! multisession gap 6750/2250 + 4500 + 150 sectors), format descriptions of NRG, MDS,
//! CDI and CCD from the documentation of the cdemu project and the free image converters
//! (only as format knowledge, no code taken over).

mod ccd;
mod cdi;
mod cue;
mod mds;
mod nrg;

use crate::container::util::{Damage, invalid, pread, pread_exact};
use crate::{BlockDevice, ImageError, Result};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Sync pattern at the start of every raw data sector.
pub(crate) const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];
/// Highest LBA (512 GiB of user data) – no optical medium holds more.
const MAX_LBA: i64 = 1 << 28;
/// Maximum number of tracks across all sessions.
const MAX_TRACKS: usize = 10_000;
/// Maximum size of a description file (cue, ccd, mds, nrg/cdi header).
pub(crate) const MAX_DESC: u64 = 16 << 20;
/// Maximum number of sectors per read access on raw sectors.
const BATCH: u64 = 32;

/// A track as the description formats provide it.
#[derive(Clone, Debug)]
pub(crate) struct Track {
    /// Session (from 1).
    pub session: u32,
    pub audio: bool,
    /// Absolute LBA of INDEX 01 (may be negative for parts before LBA 0).
    pub lba: i64,
    pub sectors: u64,
    /// Index into the file list.
    pub file: usize,
    /// File offset of the sector at `lba`.
    pub offset: u64,
    /// Stored sector size: 2048, 2336, 2352, 2368 or 2448.
    pub sector_size: u32,
    /// Mode 2 (for raw sectors without sync pattern: user data from 24 instead of 16).
    pub mode2: bool,
}

/// A data range mapped onto the device.
#[derive(Clone, Debug)]
struct Extent {
    lba: u64,
    sectors: u64,
    file: usize,
    offset: u64,
    sector_size: u32,
    /// User data offset if a raw sector has no sync pattern; None = zeros.
    fallback: Option<u32>,
}

impl Extent {
    fn end(&self) -> u64 {
        self.lba + self.sectors
    }
    fn cooked(&self) -> bool {
        self.sector_size == 2048
    }
}

/// CD/DVD image as a block device with absolute addresses.
pub struct CdDevice {
    files: Vec<File>,
    extents: Vec<Extent>,
    size: u64,
    sessions: Vec<u64>,
    paths: Vec<PathBuf>,
    damage: Damage,
}

/// Address (LBA) from the header of the raw sector at `offset`, if a sync pattern is present.
pub(crate) fn header_lba(file: &File, offset: u64) -> Option<i64> {
    let mut h = [0u8; 16];
    if pread(file, offset, &mut h).ok()? != 16 || h[..12] != SYNC {
        return None;
    }
    let from_bcd = |b: u8| i64::from(b >> 4) * 10 + i64::from(b & 15);
    Some((from_bcd(h[12]) * 60 + from_bcd(h[13])) * 75 + from_bcd(h[14]) - 150)
}

/// User data offset of a raw sector according to its header (sync + mode byte).
fn raw_offset(sector: &[u8], fallback: Option<u32>) -> Option<u32> {
    if sector.get(..12) == Some(&SYNC[..]) {
        return match sector.get(15).map(|m| m & 3) {
            Some(1) => Some(16),
            Some(2) => Some(24),
            Some(0) => None,
            _ => fallback,
        };
    }
    fallback
}

impl CdDevice {
    /// Builds the device from tracks; checks sector sizes, file boundaries and overlaps.
    pub(crate) fn build(
        fmt: &'static str,
        files: Vec<File>,
        paths: Vec<PathBuf>,
        tracks: &[Track],
    ) -> Result<CdDevice> {
        let corrupt = |d: String| ImageError::corrupt(fmt, d);
        if tracks.len() > MAX_TRACKS {
            return Err(corrupt(format!(
                "implausibly many tracks ({})",
                tracks.len()
            )));
        }
        let damage = Damage::new(fmt);
        let mut lens = Vec::with_capacity(files.len());
        for f in &files {
            lens.push(f.metadata()?.len());
        }
        let mut extents = Vec::new();
        let mut end_lba: u64 = 0;
        let mut sessions: Vec<(u32, u64)> = Vec::new();
        for (i, t) in tracks.iter().enumerate() {
            let n = i + 1;
            if !matches!(t.sector_size, 2048 | 2336 | 2352 | 2368 | 2448) {
                return Err(corrupt(format!(
                    "track {n}: unknown sector size {}",
                    t.sector_size
                )));
            }
            let sectors = i64::try_from(t.sectors)
                .ok()
                .filter(|s| *s <= MAX_LBA)
                .ok_or_else(|| corrupt(format!("track {n}: implausible length {}", t.sectors)))?;
            if t.lba < -MAX_LBA || t.lba > MAX_LBA || t.lba + sectors > MAX_LBA {
                return Err(corrupt(format!("track {n}: implausible address {}", t.lba)));
            }
            if sectors == 0 {
                continue;
            }
            let ss = u64::from(t.sector_size);
            let flen = *lens
                .get(t.file)
                .ok_or_else(|| corrupt(format!("track {n}: file missing")))?;
            let bytes = t
                .sectors
                .checked_mul(ss)
                .and_then(|b| b.checked_add(t.offset))
                .ok_or_else(|| corrupt(format!("track {n}: offset overflows")))?;
            if bytes > flen {
                // Truncated track file: the rest reads as zeros.
                damage.note(format!(
                    "track {n}: data up to byte {bytes}, file has only {flen} bytes – the rest reads as zeros"
                ));
            }
            end_lba = end_lba.max((t.lba + sectors).max(0) as u64);
            if t.audio {
                continue;
            }
            // Parts before LBA 0 are not addressable.
            let skip = (-t.lba).max(0) as u64;
            if skip >= t.sectors {
                continue;
            }
            let lba = t.lba.max(0) as u64;
            let fallback = match t.sector_size {
                2048 => Some(0),
                2336 => Some(8),
                _ if t.mode2 => Some(24),
                _ => Some(16),
            };
            extents.push(Extent {
                lba,
                sectors: t.sectors - skip,
                file: t.file,
                offset: t.offset + skip * ss,
                sector_size: t.sector_size,
                fallback,
            });
            match sessions.iter_mut().find(|(s, _)| *s == t.session) {
                Some((_, start)) => *start = (*start).min(lba),
                None => sessions.push((t.session, lba)),
            }
        }
        if extents.is_empty() {
            return Err(ImageError::Unsupported(
                "audio CD without data track – audio tracks are not read".into(),
            ));
        }
        extents.sort_by_key(|e| e.lba);
        // Overlapping data tracks: drop the later one (reported), the rest stays readable.
        let mut kept: Vec<Extent> = Vec::with_capacity(extents.len());
        for e in extents {
            if let Some(a) = kept.last()
                && a.end() > e.lba
            {
                damage.note(format!(
                    "data tracks overlap (LBA {} and {}), the second one is not read",
                    a.lba, e.lba
                ));
                continue;
            }
            kept.push(e);
        }
        let extents = kept;
        let mut sessions: Vec<u64> = sessions.into_iter().map(|(_, l)| l).collect();
        sessions.sort_unstable();
        sessions.dedup();
        Ok(CdDevice {
            files,
            extents,
            size: end_lba * 2048,
            sessions,
            paths,
            damage,
        })
    }

    /// Like [`CdDevice::build`]; tracks without sync pattern are read as zeros (image without
    /// description: audio and data cannot be told apart). Where the addresses in the sector
    /// headers jump forward (further session, gap not in the image), a new part starts at its
    /// own address.
    fn build_bare(path: &Path, sector_size: u32) -> Result<CdDevice> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let sectors = len / u64::from(sector_size);
        let parts = bare_parts(&file, sectors, sector_size);
        let tracks: Vec<Track> = parts
            .iter()
            .enumerate()
            .map(|(i, &(first, shift))| Track {
                session: i as u32 + 1,
                audio: false,
                lba: (first + shift) as i64,
                sectors: parts.get(i + 1).map_or(sectors, |p| p.0) - first,
                file: 0,
                offset: first * u64::from(sector_size),
                sector_size,
                mode2: false,
            })
            .collect();
        let mut dev = CdDevice::build("bin", vec![file], vec![path.to_path_buf()], &tracks)?;
        for e in &mut dev.extents {
            e.fallback = None;
        }
        Ok(dev)
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.paths.clone()
    }

    /// Reads `out` from byte `pos` sector by sector after a failed read (`err`); what stays
    /// unreadable becomes zeros and is reported.
    fn read_sectors(&self, e: &Extent, pos: u64, out: &mut [u8], err: io::Error) {
        let mut bad: Option<(u64, u64, io::Error)> = None;
        let mut done = 0usize;
        while done < out.len() {
            let at = pos + done as u64;
            let within = (at % 2048) as usize;
            let n = (2048 - within).min(out.len() - done);
            let dst = &mut out[done..done + n];
            match self.read_extent(e, at / 2048, within, dst) {
                Ok(()) => {
                    if let Some((start, len, err)) = bad.take() {
                        self.damage.bad(start, len, &err);
                    }
                }
                Err(err) => {
                    dst.fill(0);
                    match &mut bad {
                        Some((_, len, _)) => *len += n as u64,
                        None => bad = Some((at, n as u64, err)),
                    }
                }
            }
            done += n;
        }
        if let Some((start, len, _)) = bad {
            self.damage.bad(start, len, &err);
        }
    }

    fn read_extent(&self, e: &Extent, lba: u64, within: usize, out: &mut [u8]) -> io::Result<()> {
        let file = self
            .files
            .get(e.file)
            .ok_or_else(|| invalid("track file missing"))?;
        let ss = u64::from(e.sector_size);
        let rel = lba - e.lba;
        if e.cooked() {
            return pread_exact(file, e.offset + rel * ss + within as u64, out);
        }
        // Read raw sectors in batches and copy out the user data.
        let nsec = ((within + out.len()).div_ceil(2048) as u64).min(e.sectors - rel);
        let mut raw = vec![0u8; (nsec * ss) as usize];
        pread_exact(file, e.offset + rel * ss, &mut raw)?;
        let mut done = 0usize;
        let mut w = within;
        for sector in raw.chunks_exact(ss as usize) {
            if done >= out.len() {
                break;
            }
            let n = (2048 - w).min(out.len() - done);
            let dst = &mut out[done..done + n];
            let data_off = if e.sector_size == 2336 {
                e.fallback
            } else {
                raw_offset(sector, e.fallback)
            };
            match data_off.and_then(|o| sector.get(o as usize + w..o as usize + w + n)) {
                Some(src) => dst.copy_from_slice(src),
                None => dst.fill(0),
            }
            done += n;
            w = 0;
        }
        Ok(())
    }
}

impl BlockDevice for CdDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn session_starts(&self) -> Vec<u64> {
        self.sessions.clone()
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.warnings()
    }

    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        self.damage.ranges()
    }

    fn damage_in(
        &self,
        offset: u64,
        len: u64,
        out: &mut dyn FnMut(u64, u64, crate::damage::DamageKind),
    ) {
        self.damage.overlap(offset, len, out)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.size - offset) as usize;
        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            let lba = pos / 2048;
            let within = (pos % 2048) as usize;
            let idx = self.extents.partition_point(|e| e.lba <= lba);
            let cur = idx
                .checked_sub(1)
                .and_then(|i| self.extents.get(i))
                .filter(|e| lba < e.end());
            match cur {
                Some(e) => {
                    let cap = if e.cooked() {
                        (e.end() - lba) * 2048 - within as u64
                    } else {
                        ((e.end() - lba).min(BATCH)) * 2048 - within as u64
                    };
                    let n = ((want - done) as u64).min(cap) as usize;
                    let dst = &mut buf[done..done + n];
                    if let Err(err) = self.read_extent(e, lba, within, dst) {
                        // Truncated or unreadable track file: only the sectors concerned are
                        // zeros, reported.
                        self.read_sectors(e, pos, dst, err);
                    }
                    done += n;
                }
                None => {
                    let next = self
                        .extents
                        .get(idx)
                        .map_or(self.size, |e| e.lba.saturating_mul(2048));
                    let n = ((want - done) as u64).min(next.saturating_sub(pos).max(1)) as usize;
                    buf[done..done + n].fill(0);
                    done += n;
                }
            }
        }
        Ok(done)
    }
}

// ------------------------------------------------------------------ parser helpers

/// MSF `mm:ss:ff` → sectors (without the 150-sector offset).
pub(crate) fn parse_msf(s: &str) -> Option<u64> {
    let mut it = s.split(':');
    let m: u64 = it.next()?.trim().parse().ok()?;
    let sec: u64 = it.next()?.trim().parse().ok()?;
    let f: u64 = it.next()?.trim().parse().ok()?;
    if it.next().is_some() || sec >= 60 || f >= 75 || m > 10_000 {
        return None;
    }
    Some((m * 60 + sec) * 75 + f)
}

/// BCD byte → number (invalid BCD is read as binary).
pub(crate) fn bcd(b: u8) -> u8 {
    if b >> 4 <= 9 && b & 15 <= 9 {
        (b >> 4) * 10 + (b & 15)
    } else {
        b
    }
}

/// Reads a whole description file (at most [`MAX_DESC`]).
pub(crate) fn read_desc(path: &Path, fmt: &'static str) -> Result<Vec<u8>> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    if len > MAX_DESC {
        return Err(ImageError::corrupt(fmt, "description file too large"));
    }
    let mut v = vec![0u8; len as usize];
    let n = pread(&f, 0, &mut v)?;
    v.truncate(n);
    Ok(v)
}

/// Text of a description file (UTF-8 with BOM, otherwise Latin-1).
pub(crate) fn desc_text(b: &[u8]) -> String {
    let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b);
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

/// Looks up `name` (path from a description) relative to the directory of `base`,
/// case-insensitively. Absolute paths and `..` do not leave the directory: then only
/// the file name is looked up in the directory.
pub(crate) fn find_sibling(base: &Path, name: &str, fmt: &'static str) -> Result<PathBuf> {
    let dir = base.parent().unwrap_or_else(|| Path::new("."));
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let rel = crate::normalize_path(name)
        .filter(|_| !name.starts_with('/') && !name.starts_with('\\') && !name.contains(':'));
    if let Some(rel) = &rel
        && let Some(p) = lookup(dir, rel)
    {
        return Ok(p);
    }
    let base_name = name.rsplit(['/', '\\']).next().unwrap_or("");
    // `C:x` (drive-relative on Windows) would leave the directory when joined.
    if !base_name.is_empty()
        && base_name != ".."
        && base_name != "."
        && !base_name.contains(':')
        && let Some(p) = lookup(dir, base_name)
    {
        return Ok(p);
    }
    if rel.is_none() && base_name.is_empty() {
        return Err(ImageError::corrupt(
            fmt,
            format!("invalid reference to file {name:?}"),
        ));
    }
    Err(ImageError::NotFound(
        dir.join(base_name).display().to_string(),
    ))
}

/// Resolves `rel` (with `/`) under `dir`, each segment case-insensitively.
fn lookup(dir: &Path, rel: &str) -> Option<PathBuf> {
    let exact = dir.join(rel);
    if exact.is_file() {
        return Some(exact);
    }
    let segs: Vec<&str> = rel.split('/').collect();
    let mut cur = dir.to_path_buf();
    for (i, seg) in segs.iter().enumerate() {
        let direct = cur.join(seg);
        if direct.exists() {
            cur = direct;
            continue;
        }
        let found = std::fs::read_dir(&cur)
            .ok()?
            .take(100_000)
            .filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(seg))?;
        cur = found.path();
        if i + 1 < segs.len() && !cur.is_dir() {
            return None;
        }
    }
    cur.is_file().then_some(cur)
}

/// Same file with a different extension (case-insensitive), if present.
pub(crate) fn sibling_ext(path: &Path, ext: &str) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_string_lossy().to_string();
    for e in [ext.to_ascii_lowercase(), ext.to_ascii_uppercase()] {
        let p = path.with_file_name(format!("{stem}.{e}"));
        if p.is_file() {
            return Some(p);
        }
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty())?;
    let want = format!("{stem}.{ext}");
    std::fs::read_dir(dir)
        .ok()?
        .take(100_000)
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&want))
        .map(|e| e.path())
        .filter(|p| p.is_file())
}

/// File list without duplicates; returns the index of `p`.
pub(crate) fn add_file(
    paths: &mut Vec<PathBuf>,
    files: &mut Vec<File>,
    p: PathBuf,
) -> Result<usize> {
    if let Some(i) = paths.iter().position(|x| *x == p) {
        return Ok(i);
    }
    files.push(File::open(&p)?);
    paths.push(p);
    Ok(paths.len() - 1)
}

/// Checks raw sectors with sync pattern in sector 0 or 16; returns the sector size.
fn bare_sector_size(file: &File, len: u64) -> Option<u32> {
    for ss in [2352u32, 2448] {
        for sec in [0u64, 16] {
            let off = sec * u64::from(ss);
            if off + u64::from(ss) > len {
                continue;
            }
            let mut h = [0u8; 16];
            if pread(file, off, &mut h).ok() != Some(16) {
                continue;
            }
            if h[..12] == SYNC && matches!(h[15], 1 | 2) {
                // The second sector must match as well (confirms the grid), if present.
                let off2 = off + u64::from(ss);
                if off2 + 16 <= len {
                    let mut h2 = [0u8; 16];
                    if pread(file, off2, &mut h2).ok() != Some(16) || h2[..12] != SYNC {
                        continue;
                    }
                }
                return Some(ss);
            }
        }
    }
    None
}

/// Parts of a raw image without description: (first sector in the file, how far its address lies
/// behind that position). Compares the addresses in the sector headers with the position at
/// intervals; only a jump forward that two sectors in a row confirm starts a new part.
fn bare_parts(file: &File, sectors: u64, sector_size: u32) -> Vec<(u64, u64)> {
    /// Interval in sectors; a session is longer (at least one track of 4 seconds).
    const STEP: u64 = 256;
    /// More sessions than a CD can hold.
    const MAX_PARTS: usize = 99;
    let shift = |s: u64| {
        let lba = header_lba(file, s.checked_mul(u64::from(sector_size))?)?;
        u64::try_from(lba).ok()?.checked_sub(s)
    };
    let mut parts = vec![(0, 0)];
    let Some(base) = shift(0).or_else(|| shift(16)) else {
        return parts;
    };
    let (mut prev, mut cur) = (0u64, base);
    let mut s = 0;
    while s < sectors && parts.len() < MAX_PARTS {
        s = (s + STEP).min(sectors);
        let Some(new) = s.checked_sub(1).and_then(shift) else {
            continue;
        };
        if new > cur && new - base + sectors <= MAX_LBA as u64 {
            let first = (prev + 1..s).find(|&x| shift(x) == Some(new));
            if let Some(first) = first
                && (first + 1 == sectors || shift(first + 1) == Some(new))
            {
                parts.push((first, new - base));
                cur = new;
            }
        }
        prev = s - 1;
    }
    parts
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Detects and opens a raw CD/DVD format. `Ok(None)` if none matches.
/// Returns the device and `kind` (`cue`, `bin`, `nrg`, `mds`, `cdi`, `ccd`).
pub fn open(path: &Path, head: &[u8]) -> Result<Option<(CdDevice, &'static str)>> {
    if mds::is_mds(head) {
        return Ok(Some((mds::open(path)?, "mds")));
    }
    if ccd::is_ccd(head) {
        return Ok(Some((ccd::open(path)?, "ccd")));
    }
    let ext = ext_of(path);
    if cue::is_cue(head, &ext) {
        return Ok(Some((cue::open(path)?, "cue")));
    }
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if nrg::is_nrg(&file, len) {
        return Ok(Some((nrg::open(path)?, "nrg")));
    }
    if let Some(v) = cdi::footer(&file, len) {
        match cdi::open(path, v) {
            Ok(d) => return Ok(Some((d, "cdi"))),
            Err(e) if ext == "cdi" => return Err(e),
            Err(_) => {}
        }
    }
    // Data file given, description next to it.
    let sidecar = match ext.as_str() {
        "mdf" => sibling_ext(path, "mds").map(|p| ("mds", p)),
        "img" => sibling_ext(path, "ccd").map(|p| ("ccd", p)),
        "bin" => sibling_ext(path, "cue").map(|p| ("cue", p)),
        _ => None,
    };
    if let Some((kind, side)) = sidecar {
        let h = crate::container::util::head(&side, 4096)?;
        let dev = match kind {
            "mds" if mds::is_mds(&h) => Some(mds::open(&side)?),
            "ccd" if ccd::is_ccd(&h) => Some(ccd::open(&side)?),
            "cue" if cue::is_cue(&h, "cue") => {
                let d = cue::open(&side)?;
                // Only if the description actually uses this file.
                let me = std::fs::canonicalize(path).ok();
                d.paths
                    .iter()
                    .any(|p| std::fs::canonicalize(p).ok() == me)
                    .then_some(d)
            }
            _ => None,
        };
        if let Some(d) = dev {
            return Ok(Some((d, kind)));
        }
    }
    if let Some(ss) = bare_sector_size(&file, len) {
        return Ok(Some((CdDevice::build_bare(path, ss)?, "bin")));
    }
    Ok(None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Raw Mode 1 sector with sync, header and user data.
    pub(crate) fn mode1(lba: u64, data: &[u8]) -> Vec<u8> {
        let mut s = vec![0u8; 2352];
        s[..12].copy_from_slice(&SYNC);
        let a = lba + 150;
        let to_bcd = |v: u64| (((v / 10) << 4) | (v % 10)) as u8;
        s[12] = to_bcd(a / 75 / 60);
        s[13] = to_bcd(a / 75 % 60);
        s[14] = to_bcd(a % 75);
        s[15] = 1;
        s[16..2064].copy_from_slice(data);
        s
    }

    fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }

    #[test]
    fn msf_and_bcd() {
        assert_eq!(parse_msf("00:02:00"), Some(150));
        assert_eq!(parse_msf("01:00:74"), Some(4574));
        assert_eq!(parse_msf("00:60:00"), None);
        assert_eq!(parse_msf("1:2"), None);
        assert_eq!(bcd(0x12), 12);
        assert_eq!(bcd(0xAA), 0xAA);
    }

    #[test]
    fn bare_bin_reads_payload_and_zeroes_audio() {
        let d = tempfile::tempdir().unwrap();
        let mut bin = Vec::new();
        for i in 0..20u64 {
            bin.extend(mode1(i, &[i as u8 + 1; 2048]));
        }
        bin.extend(vec![7u8; 2352]); // audio without sync → zeros
        let p = write(d.path(), "x.bin", &bin);
        let head = crate::container::util::head(&p, 4096).unwrap();
        let (dev, kind) = open(&p, &head).unwrap().unwrap();
        assert_eq!(kind, "bin");
        assert_eq!(dev.size(), 21 * 2048);
        let mut b = vec![0u8; 21 * 2048];
        dev.read_exact_at(0, &mut b).unwrap();
        for i in 0..20 {
            assert!(
                b[i * 2048..(i + 1) * 2048]
                    .iter()
                    .all(|x| *x == i as u8 + 1)
            );
        }
        assert!(b[20 * 2048..].iter().all(|x| *x == 0));
        let mut x = [0u8; 3];
        dev.read_exact_at(2047, &mut x).unwrap();
        assert_eq!(x, [1, 2, 2]);
    }

    #[test]
    fn bare_bin_follows_a_jump_of_the_addresses() {
        let d = tempfile::tempdir().unwrap();
        let mut bin = Vec::new();
        for i in 0..700u64 {
            // Second session from sector 400 at LBA 11 800; one damaged header in between.
            let lba = if i < 400 { i } else { i + 11_400 };
            let lba = if i == 255 { 50_000 } else { lba };
            bin.extend(mode1(lba, &[(i % 251) as u8; 2048]));
        }
        let p = write(d.path(), "x.bin", &bin);
        let head = crate::container::util::head(&p, 4096).unwrap();
        let (dev, _) = open(&p, &head).unwrap().unwrap();
        assert_eq!(dev.session_starts(), [0, 11_800]);
        assert_eq!(dev.size(), 12_100 * 2048);
        let mut b = [0u8; 1];
        for (lba, want) in [
            (399u64, 148u8),
            (400, 0),
            (11_799, 0),
            (11_800, 149),
            (12_099, 197),
        ] {
            dev.read_exact_at(lba * 2048, &mut b).unwrap();
            assert_eq!(b[0], want, "{lba}");
        }
    }

    #[test]
    fn truncated_track_keeps_its_readable_sectors() {
        let d = tempfile::tempdir().unwrap();
        for ss in [2048u32, 2352] {
            let one = |i: u64| match ss {
                2048 => vec![i as u8 + 1; 2048],
                _ => mode1(i, &[i as u8 + 1; 2048]),
            };
            let mut bin: Vec<u8> = (0..3).flat_map(one).collect();
            bin.truncate(bin.len() - 100);
            let p = write(d.path(), "t.bin", &bin);
            let track = Track {
                session: 1,
                audio: false,
                lba: 0,
                sectors: 5,
                file: 0,
                offset: 0,
                sector_size: ss,
                mode2: false,
            };
            let dev =
                CdDevice::build("cue", vec![File::open(&p).unwrap()], vec![p], &[track]).unwrap();
            let mut b = vec![0xAAu8; 5 * 2048];
            dev.read_exact_at(0, &mut b).unwrap();
            let want = [vec![1u8; 2048], vec![2; 2048], vec![0; 3 * 2048]].concat();
            assert!(b == want, "{ss}");
            assert_eq!(dev.damaged_ranges(), [(2 * 2048, 3 * 2048)]);
        }
    }

    #[test]
    fn rejects_overlap_offsets_and_huge_values() {
        let d = tempfile::tempdir().unwrap();
        let p = write(d.path(), "a.iso", &[0u8; 2048 * 4]);
        let t = |lba: i64, sectors: u64, offset: u64| Track {
            session: 1,
            audio: false,
            lba,
            sectors,
            file: 0,
            offset,
            sector_size: 2048,
            mode2: false,
        };
        let open = || vec![File::open(&p).unwrap()];
        let paths = vec![p.clone()];
        // Overlapping tracks and tracks beyond the end of the file: readable, with a note (hardening).
        let ov = CdDevice::build("cue", open(), paths.clone(), &[t(0, 2, 0), t(1, 2, 0)]).unwrap();
        assert!(ov.warnings().iter().any(|w| w.contains("overlap")));
        let short = CdDevice::build("cue", open(), paths.clone(), &[t(0, 5, 0)]).unwrap();
        assert!(
            short
                .warnings()
                .iter()
                .any(|w| w.contains("the rest reads as zeros"))
        );
        let mut b = vec![0xAAu8; 2048];
        short.read_exact_at(4 * 2048, &mut b).unwrap();
        assert!(b.iter().all(|x| *x == 0));
        assert!(CdDevice::build("cue", open(), paths.clone(), &[t(0, 1, u64::MAX)]).is_err());
        assert!(CdDevice::build("cue", open(), paths.clone(), &[t(i64::MAX, 1, 0)]).is_err());
        assert!(CdDevice::build("cue", open(), paths.clone(), &[t(0, u64::MAX, 0)]).is_err());
        let mut bad = t(0, 1, 0);
        bad.sector_size = 1000;
        assert!(CdDevice::build("cue", open(), paths.clone(), &[bad]).is_err());
        let mut audio = t(0, 1, 0);
        audio.audio = true;
        assert!(matches!(
            CdDevice::build("cue", open(), paths.clone(), &[audio]),
            Err(ImageError::Unsupported(_))
        ));
        // Gap and session starts
        let mut s2 = t(10, 2, 4096);
        s2.session = 2;
        let dev = CdDevice::build("cue", open(), paths, &[t(0, 2, 0), s2]).unwrap();
        assert_eq!(dev.size(), 12 * 2048);
        assert_eq!(dev.session_starts(), vec![0, 10]);
    }

    #[test]
    fn sibling_lookup_stays_in_dir() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("s");
        std::fs::create_dir(&sub).unwrap();
        let cue = write(&sub, "a.cue", b"");
        write(&sub, "Data.BIN", b"x");
        write(d.path(), "outside.bin", b"x");
        assert!(find_sibling(&cue, "data.bin", "cue").is_ok());
        assert!(find_sibling(&cue, "C:\\x\\DATA.bin", "cue").is_ok());
        assert!(find_sibling(&cue, "../outside.bin", "cue").is_err());
        assert!(find_sibling(&cue, "/etc/passwd", "cue").is_err());
        assert!(find_sibling(&cue, "..", "cue").is_err());
        // Drive-relative name: never joined, even if such a file exists (Unix).
        #[cfg(unix)]
        write(&sub, "C:data.bin", b"x");
        assert!(find_sibling(&cue, "C:data.bin", "cue").is_err());
    }
}
