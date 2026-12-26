//! ISO 9660 ("CDFS") with Joliet, Rock Ridge, zisofs, El Torito and multisession (ADR 0026).
//!
//! Sources: ECMA-119 (= ISO 9660, 4th edition 2019, incl. the Enhanced Volume Descriptor of
//! ISO 9660:1999), Joliet Specification (Microsoft, 1995), IEEE P1281 SUSP 1.12 and P1282
//! RRIP 1.12 (Rock Ridge), zisofs format (`doc/zisofs_format.txt` of libisofs), El Torito
//! Bootable CD-ROM Format Specification 1.0 (Phoenix/IBM, 1995), libisoburn documentation on
//! the emulated multisession TOC on files.
//!
//! - Volume descriptors from sector 16 (2048 bytes): PVD, SVD (Joliet: escape `%/@`, `%/C`,
//!   `%/E`), Enhanced VD (version 2), boot record, terminator. Logical block size from the VD.
//! - Namespaces: best tree (Rock Ridge > Joliet > ISO 9660) without prefix; files only shown by
//!   another tree (different extent or different size) under `[joliet]/…` or
//!   `[iso9660]/…`.
//! - Boot images (El Torito) as `[boot]/boot-<n>-<platform>.img`.
//! - Multisession: session starts from the container (`BlockDevice::session_starts`) or searched
//!   for (see [`find_sessions`]). Main tree = last session; files of earlier sessions
//!   whose extent+size no longer occurs in the last one, as `[deleted]/session-<n>/…`.
//! - Damaged primary volume descriptor: the Joliet tree is used, with a note.
//! - Interleave (file unit size/gap) is read; multi-extent files are assembled.

mod boot;
mod dir;
mod zisofs;

use super::FileSystem;
use super::util::{
    Damage, Index, RunList, RunReader, allocated_bytes, le16, le32, read_vec, sub, u8_at,
};
use crate::{BlockDevice, Entry, ImageError, ReadSeek, Result};
use dir::{FileRec, Ns, Tree};
use std::collections::HashSet;
use std::sync::Arc;

pub(super) const FMT: &str = "iso9660";
/// Sector size for volume descriptors, El Torito and session addresses.
pub(super) const SECTOR: u64 = 2048;
/// At most this many volume descriptors per session.
const MAX_VDS: u64 = 64;
/// At most this many sessions (a CD has at most 99).
const MAX_SESSIONS: usize = 99;
/// Search window after the end of a session (lead-out/lead-in: 11 400 or 6 900 sectors).
const SESSION_GAP: u64 = 20_000;
/// At most this many runs for a file with interleave.
const MAX_INTERLEAVE_RUNS: u64 = 1 << 22;
/// Upper limit for a boot image without a size.
const MAX_BOOT_GUESS: u64 = 64 << 20;

/// Recognises the file system from `head` (first [`super::HEAD_LEN`] bytes) and opens it.
pub(crate) fn probe(
    dev: &Arc<dyn BlockDevice>,
    head: &[u8],
) -> Result<Option<Box<dyn FileSystem>>> {
    // Sector 17: the first volume descriptor may be damaged ([`read_vds`]).
    let at_start =
        head.get(32769..32774) == Some(b"CD001") || head.get(34816..34822) == Some(b"\x02CD001");
    // If the container knows sessions, the first may also start elsewhere.
    let elsewhere = !at_start
        && dev
            .session_starts()
            .iter()
            .take(MAX_SESSIONS)
            .any(|&s| is_vd(dev.as_ref(), s.saturating_add(16)));
    if !at_start && !elsewhere {
        return Ok(None);
    }
    Ok(Some(Box::new(Iso::open(dev.clone())?)))
}

fn is_vd(dev: &dyn BlockDevice, sector: u64) -> bool {
    let mut b = [0u8; 6];
    sector
        .checked_mul(SECTOR)
        .is_some_and(|o| dev.read_exact_at(o, &mut b).is_ok() && &b[1..6] == b"CD001")
}

/// zisofs information from the ZF entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Zf {
    pub algo: [u8; 2],
    pub header: u8,
    pub log2: u8,
    /// Uncompressed size.
    pub size: u64,
}

/// A data area (extent) of a file.
#[derive(Debug, Clone, Copy)]
struct Ext {
    off: u64,
    len: u64,
    /// Interleave: unit and gap in logical blocks (0 = contiguous).
    unit: u8,
    gap: u8,
    lbs: u64,
}

/// Where the data of a file lies.
#[derive(Debug, Clone, Default)]
pub(super) struct Loc {
    exts: Vec<Ext>,
    zf: Option<Zf>,
}

impl Loc {
    pub(super) fn push(&mut self, off: u64, len: u64, unit: u8, gap: u8, lbs: u64) {
        self.exts.push(Ext {
            off,
            len,
            unit,
            gap,
            lbs,
        });
    }

    /// Bytes on the storage medium (sum of the extent lengths).
    fn raw_size(&self) -> u64 {
        self.exts.iter().fold(0u64, |s, e| s.saturating_add(e.len))
    }

    /// File size (uncompressed for zisofs).
    fn size(&self) -> u64 {
        match self.zf {
            Some(z) if self.exts.len() == 1 => z.size,
            _ => self.raw_size(),
        }
    }

    fn first_off(&self) -> Option<u64> {
        self.exts.first().map(|e| e.off)
    }

    /// Comparison key between namespaces and sessions: (data start, length).
    fn key(&self) -> Option<(u64, u64)> {
        let raw = self.raw_size();
        (raw > 0).then(|| (self.first_off().unwrap_or(0), raw))
    }

    fn runs(&self) -> Result<Vec<super::util::Run>> {
        let mut rl = RunList::new();
        let mut logical = 0u64;
        for e in &self.exts {
            if e.unit == 0 || e.gap == 0 {
                rl.push(logical, e.len, Some(e.off));
            } else {
                let unit = e.unit as u64 * e.lbs;
                let stride = (e.unit as u64 + e.gap as u64) * e.lbs;
                let n = e.len.div_ceil(unit);
                if n > MAX_INTERLEAVE_RUNS {
                    return Err(ImageError::Unsupported(format!(
                        "ISO 9660: interleave with {n} units is not read"
                    )));
                }
                for k in 0..n {
                    let phys = (k * stride)
                        .checked_add(e.off)
                        .ok_or_else(|| ImageError::corrupt(FMT, "interleave overflow"))?;
                    rl.push(logical + k * unit, unit.min(e.len - k * unit), Some(phys));
                }
            }
            logical = logical
                .checked_add(e.len)
                .ok_or_else(|| ImageError::corrupt(FMT, "file size overflow"))?;
        }
        Ok(rl.finish(logical))
    }
}

/// Root of a tree from a volume descriptor.
#[derive(Debug, Clone, Copy)]
pub(super) struct Vd {
    pub lbs: u64,
    pub root_off: u64,
    pub root_len: u64,
}

/// The volume descriptors of a session.
#[derive(Debug, Clone)]
struct Session {
    start: u64,
    pvd: Vd,
    /// Volume space size (logical blocks) from the PVD.
    vss: u64,
    joliet: Option<Vd>,
    evd: Option<Vd>,
    catalog: Option<u64>,
    /// The PVD is damaged; `pvd` is the Joliet descriptor.
    pvd_lost: bool,
}

fn parse_vd(b: &[u8]) -> Option<Vd> {
    let lbs = le16(b, 128) as u64;
    if !matches!(lbs, 512 | 1024 | 2048) {
        return None;
    }
    let root = sub(b, 156, 34);
    if u8_at(root, 0) < 34 || u8_at(root, 25) & 0x02 == 0 {
        return None;
    }
    let extent = le32(root, 2) as u64 + u8_at(root, 1) as u64;
    let root_len = le32(root, 10) as u64;
    (root_len > 0).then_some(Vd {
        lbs,
        root_off: extent * lbs,
        root_len,
    })
}

/// Reads the volume descriptor set from sector `start + 16`; `None` without a valid PVD or, in
/// its place, a Joliet descriptor.
fn read_vds(dev: &dyn BlockDevice, start: u64) -> Option<Session> {
    let mut pvd = None;
    let mut vss = 0;
    let mut joliet_vss = 0;
    let mut joliet = None;
    let mut evd = None;
    let mut catalog = None;
    for i in 0..MAX_VDS {
        let off = start.checked_add(16 + i)?.checked_mul(SECTOR)?;
        let b = match read_vec(dev, off, SECTOR as usize, FMT) {
            Ok(b) if &b[1..6] == b"CD001" => b,
            // The PVD comes first; the others may be intact.
            _ if i == 0 => continue,
            _ => break,
        };
        let space = le32(&b, 80) as u64 * le16(&b, 128) as u64 / SECTOR;
        match b[0] {
            0 if sub(&b, 7, 23) == b"EL TORITO SPECIFICATION" => {
                catalog.get_or_insert(le32(&b, 0x47) as u64);
            }
            1 if pvd.is_none() => {
                pvd = parse_vd(&b);
                vss = space;
            }
            2 if b[6] == 2 => evd = evd.or(parse_vd(&b)),
            2 if b[88] == b'%' && b[89] == b'/' && matches!(b[90], b'@' | b'C' | b'E') => {
                if joliet.is_none() {
                    joliet = parse_vd(&b);
                    joliet_vss = space;
                }
            }
            255 => break,
            _ => {}
        }
    }
    let pvd_lost = pvd.is_none();
    Some(Session {
        start,
        pvd: pvd.or(joliet)?,
        vss: if pvd_lost { joliet_vss } else { vss },
        joliet,
        evd,
        catalog,
        pvd_lost,
    })
}

/// Plausible as a separate session from `start`: the root extent lies within the session.
fn plausible(s: &Session) -> bool {
    s.pvd.root_off >= s.start.saturating_mul(SECTOR)
}

/// Session starts (sectors). Without information from the container:
/// 1. session from 0 (sector 16) and from 32 (emulated TOC of xorriso/growisofs on files and
///    DVD+RW: sector 16 carries a copy of the newest session, the first starts at 32);
/// 2. forward from the last session found: another VD set in a window
///    of [`SESSION_GAP`] sectors after its end (volume space size absolute or relative to the
///    session start), only with a root extent inside the new session;
/// 3. duplicates (same root extent) count once, the later copy applies;
/// 4. if the session sector 16 is a copy of was not found (2. ended earlier), it still is the
///    newest one: its root extent lies behind that of the last session found.
fn find_sessions(dev: &dyn BlockDevice, damage: &Damage) -> Vec<Session> {
    let mut out: Vec<Session> = Vec::new();
    for &s in dev.session_starts().iter().take(MAX_SESSIONS) {
        if let Some(v) = read_vds(dev, s) {
            out.push(v);
        } else if let Some(off) = s.checked_add(16).and_then(|x| x.checked_mul(SECTOR))
            && let Err(e) = read_vec(dev, off, SECTOR as usize, FMT)
        {
            damage.note("session unreadable", || format!("sector {s}: {e}"));
        }
    }
    let searched = out.is_empty();
    if searched {
        out.extend(read_vds(dev, 0));
        if let Some(v) = read_vds(dev, 32).filter(plausible) {
            out.push(v);
        }
        let mut cur = out.iter().max_by_key(|s| s.start).cloned();
        while let Some(s) = cur.take() {
            if out.len() >= MAX_SESSIONS {
                break;
            }
            if let Some(n) = scan_after(dev, &s, damage) {
                out.push(n.clone());
                cur = Some(n);
            }
        }
    }
    out.sort_by_key(|s| s.start);
    // Duplicates: same root extent → keep only the later session
    let mut seen = HashSet::new();
    let mut keep: Vec<Session> = Vec::new();
    for s in out.into_iter().rev() {
        if seen.insert(s.pvd.root_off) {
            keep.push(s);
        }
    }
    keep.reverse();
    if searched
        && let [first, .., last] = keep.as_slice()
        && first.start == 0
        && first.pvd.root_off > last.pvd.root_off
    {
        keep.rotate_left(1);
    }
    keep
}

/// Searches for the VD set of the next session after the end of `s`: windows after the absolute
/// and after the relative end (volume space size is one or the other depending on the burning program).
fn scan_after(dev: &dyn BlockDevice, s: &Session, damage: &Damage) -> Option<Session> {
    let rel_end = s.start.saturating_add(s.vss);
    let mut windows = vec![rel_end];
    if s.vss > s.start + 16 && s.vss < rel_end {
        windows.insert(0, s.vss);
    }
    let mut done = 0u64;
    let mut bad = 0u64;
    for lo in windows {
        let lo = lo.max(done);
        let hi = lo.saturating_add(SESSION_GAP);
        // Unreadable sectors before a session found are the lead-out and lead-in.
        if let Some(v) = scan(dev, lo, hi, &mut bad) {
            return Some(v);
        }
        done = hi;
    }
    if bad > 0 {
        damage.plain(format!(
            "ISO 9660: {bad} sectors not readable while searching for later sessions, one may be missing"
        ));
    }
    None
}

/// Searches for a plausible VD set starting in `lo..hi` (sectors); counts unreadable sectors in
/// `bad`.
fn scan(dev: &dyn BlockDevice, lo: u64, hi: u64, bad: &mut u64) -> Option<Session> {
    const CHUNK: u64 = 256;
    /// Sectors per read where a chunk is unreadable. The volume descriptors follow 16 sectors
    /// of the system area, so a gap in front of a session never shares a read with them.
    const PART: usize = 16;
    let sectors = dev.size() / SECTOR;
    let end = hi.saturating_add(16).min(sectors);
    let mut sec = lo.saturating_add(16);
    while sec < end {
        let n = CHUNK.min(end - sec);
        let len = (n * SECTOR) as usize;
        let buf = read_vec(dev, sec * SECTOR, len, FMT).unwrap_or_else(|_| {
            let mut b = vec![0u8; len];
            let mut at = sec * SECTOR;
            for part in b.chunks_mut(PART * SECTOR as usize) {
                if dev.read_exact_at(at, part).is_err() {
                    part.fill(0);
                    *bad += part.len() as u64 / SECTOR;
                }
                at += part.len() as u64;
            }
            b
        });
        for k in 0..n {
            let b = sub(&buf, (k * SECTOR) as usize, 6);
            if b.len() == 6
                && b[0] == 1
                && &b[1..6] == b"CD001"
                && let Some(v) = read_vds(dev, sec + k - 16).filter(plausible)
            {
                return Some(v);
            }
        }
        sec += n;
    }
    None
}

/// Trees of a session, best first: (prefix, tree). Unreadable trees next to readable ones end up
/// in `damage`.
fn trees(
    dev: &dyn BlockDevice,
    s: &Session,
    only_best: bool,
    damage: &Damage,
) -> Result<Vec<(&'static str, Tree)>> {
    let mut cands: Vec<(&'static str, Vd, Ns)> = Vec::new();
    let rr = dir::susp_skip(dev, &s.pvd).filter(|_| !s.pvd_lost);
    if s.pvd_lost {
        damage.plain(
            "ISO 9660: primary volume descriptor damaged, only the Joliet directory tree is shown"
                .to_string(),
        );
    }
    if let Some(skip) = rr {
        cands.push(("", s.pvd, Ns::RockRidge(skip)));
    }
    if let Some(j) = s.joliet {
        cands.push(("[joliet]", j, Ns::Joliet));
    }
    if let Some(e) = s.evd {
        cands.push(("[iso9660]", e, Ns::Plain));
    } else if rr.is_none() && !s.pvd_lost {
        // With Rock Ridge the plain ISO tree is the same tree.
        cands.push(("[iso9660]", s.pvd, Ns::Plain));
    }
    let mut out = Vec::new();
    let mut err = None;
    let mut failed = Vec::new();
    for (prefix, vd, ns) in cands {
        match dir::walk(dev, &vd, ns, damage) {
            Ok(t) => {
                out.push((prefix, t));
                if only_best {
                    break;
                }
            }
            Err(e) => {
                let name = if prefix.is_empty() {
                    "Rock Ridge"
                } else {
                    prefix
                };
                failed.push(format!("{name}: {e}"));
                err.get_or_insert(e);
            }
        }
    }
    match (out.is_empty(), err) {
        (true, Some(e)) => Err(e),
        _ => {
            for f in failed {
                damage.note("directory tree unreadable", || f);
            }
            Ok(out)
        }
    }
}

fn entry_of(f: &FileRec, path: String) -> Entry {
    let mut e = Entry::new(path, f.loc.size());
    e.mtime = f.mtime;
    e.ctime = f.ctime;
    e.atime = f.atime;
    e.btime = f.btime;
    e.inode = Some(f.lba.to_string());
    e
}

pub(crate) struct Iso {
    dev: Arc<dyn BlockDevice>,
    index: Index<Loc>,
    /// Skipped damaged parts (ADR 0065).
    damage: Damage,
}

impl Iso {
    fn open(dev: Arc<dyn BlockDevice>) -> Result<Iso> {
        let damage = Damage::default();
        let sessions = find_sessions(dev.as_ref(), &damage);
        let Some(last) = sessions.last() else {
            return Err(ImageError::corrupt(
                FMT,
                "no valid primary volume descriptor",
            ));
        };
        let cur = trees(dev.as_ref(), last, false, &damage)?;
        let mut items: Vec<(Entry, Loc)> = Vec::new();

        // Keys of all namespaces of the last session
        let mut keys: HashSet<(u64, u64)> = HashSet::new();
        let mut empty: HashSet<String> = HashSet::new();
        let mut bounds: Vec<u64> = Vec::new();
        for (_, t) in &cur {
            for f in &t.files {
                match f.loc.key() {
                    Some(k) => {
                        keys.insert(k);
                    }
                    None => {
                        empty.insert(f.path.to_lowercase());
                    }
                }
                bounds.extend(f.loc.exts.iter().map(|e| e.off));
            }
            bounds.extend(t.dirs.iter().copied());
        }

        // Main tree and files only shown by other namespaces
        let mut main_keys: HashSet<(u64, u64)> = HashSet::new();
        let mut main_empty: HashSet<String> = HashSet::new();
        for (i, (prefix, t)) in cur.iter().enumerate() {
            for f in &t.files {
                let path = if i == 0 {
                    match f.loc.key() {
                        Some(k) => main_keys.insert(k),
                        None => main_empty.insert(f.path.to_lowercase()),
                    };
                    f.path.clone()
                } else {
                    let same = match f.loc.key() {
                        Some(k) => main_keys.contains(&k),
                        None => main_empty.contains(&f.path.to_lowercase()),
                    };
                    if same {
                        continue;
                    }
                    format!("{prefix}/{}", f.path)
                };
                items.push((entry_of(f, path), f.loc.clone()));
            }
        }

        // El Torito
        if let Some(cat) = last.catalog {
            bounds.push(cat.saturating_mul(SECTOR));
            bounds.push(dev.size());
            bounds.sort_unstable();
            for (n, b) in boot::catalog(dev.as_ref(), cat).into_iter().enumerate() {
                let Some(off) = b.rba.checked_mul(SECTOR) else {
                    continue;
                };
                let next = bounds.iter().copied().find(|&x| x > off).unwrap_or(off);
                let size = b
                    .size
                    .unwrap_or(MAX_BOOT_GUESS)
                    .min(next.saturating_sub(off));
                if size == 0 {
                    continue;
                }
                let path = format!(
                    "[boot]/boot-{}-{}.img",
                    n + 1,
                    boot::platform_name(b.platform)
                );
                let mut e = Entry::new(path, size);
                e.inode = Some(b.rba.to_string());
                let mut loc = Loc::default();
                loc.push(off, size, 0, 0, SECTOR);
                items.push((e, loc));
            }
        }

        // Earlier sessions: whatever is missing in the last one counts as deleted/overwritten. From the
        // youngest to the oldest; a file appears only under the last session that has it.
        let earlier = sessions.len() - 1;
        for (n, s) in sessions.iter().enumerate().take(earlier).rev() {
            let ts = match trees(dev.as_ref(), s, true, &damage) {
                Ok(ts) => ts,
                Err(e) => {
                    damage.note("session unreadable", || format!("session {}: {e}", n + 1));
                    continue;
                }
            };
            let state = format!("session-{}", n + 1);
            for (_, t) in &ts {
                for f in &t.files {
                    let gone = match f.loc.key() {
                        Some(k) => keys.insert(k),
                        None => empty.insert(f.path.to_lowercase()),
                    };
                    if gone {
                        let mut e = entry_of(f, String::new());
                        let d = Entry::deleted(&state, &f.path, e.size);
                        e.path = d.path;
                        e.deleted = d.deleted;
                        items.push((e, f.loc.clone()));
                    }
                }
            }
        }
        super::util::check_count(items.len(), FMT)?;
        Ok(Iso {
            dev,
            index: Index::new(items),
            damage,
        })
    }
}

impl FileSystem for Iso {
    fn kind(&self) -> &'static str {
        "iso9660"
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Primary volume descriptor in sector 16: volume identifier from byte 40 (32 characters).
        let mut pvd = [0u8; 2048];
        if self.dev.read_exact_at(16 * 2048, &mut pvd).is_err() || &pvd[1..6] != b"CD001" {
            return super::VolumeInfo::default();
        }
        super::VolumeInfo {
            label: super::fixed_label(&pvd[40..72]),
            serial: None,
            uuid: None,
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn warnings(&self) -> Vec<String> {
        self.damage.list()
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        let loc = self.index.get(path)?;
        let raw = loc.raw_size();
        if loc.exts.iter().any(|e| {
            e.off
                .checked_add(e.len)
                .is_none_or(|end| end > self.dev.size())
        }) {
            return Err(ImageError::corrupt(
                FMT,
                format!("data area outside the device: {path}"),
            ));
        }
        let rd = RunReader::new(self.dev.clone(), loc.runs()?, raw);
        match loc.zf {
            Some(zf) if loc.exts.len() == 1 => Ok(Box::new(zisofs::ZisoReader::new(rd, zf)?)),
            _ => Ok(Box::new(rd)),
        }
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        let loc = self.index.get(path).ok()?;
        Some(allocated_bytes(&loc.runs().ok()?))
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        self.index.get(path).ok()?.first_off()
    }
}

#[cfg(test)]
mod tests;
