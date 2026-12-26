//! NTFS (read-only), following the public format descriptions (libyal "New Technologies
//! File System (NTFS)", Linux kernel documentation). Reads the $MFT with fixups, attribute
//! lists, resident and non-resident $DATA attributes with run lists, LZNT1-compressed data,
//! WOF-compressed files ([`wof`], ADR 0038) and alternate data streams (as `path:stream`).
//! Directories are built from the parent references of the $FILE_NAME attributes; Win32
//! names are preferred over DOS names. Symlinks and junctions (reparse points) are skipped.
//!
//! Deleted files (`[deleted]/mft/…`, ADR 0028): on deletion the MFT record keeps its names,
//! times and run list; only the in-use flag is cleared, the sequence number incremented and
//! the clusters released in `$Bitmap`. Free records with a `FILE` signature therefore appear
//! with their original path. The parent chain runs through allocated and free directory
//! records; if the sequence number of the parent reference does not match (record reused) or
//! the record is missing, the file is placed under `[deleted]/mft/[orphan]/…`, as
//! `inode-<n>` if it has no name. The content is only delivered if it is resident, or if all
//! clusters of the run list are free according to `$Bitmap` and the run list covers the
//! whole file; otherwise the file has size 0 (name and times remain). Free extension records
//! of a free base record are added via its attribute list. Not detected: free clusters that
//! in the meantime belonged to another file that has since been deleted as well.
//!
//! If the MFT record has been reused, three further sources still provide names (without
//! content, size 0): `$Extend\$UsnJrnl:$J` (`[deleted]/usn/…`), the slack of the `$I30` index
//! blocks (`[deleted]/i30/…`) and `$LogFile` (`[deleted]/logfile/…`), see [`journals`] and
//! [`logfile`]. Each file appears at most once, precedence `mft` > `usn` > `i30` >
//! `logfile`.
//!
//! System files (`$MFT`, `$LogFile`, `$Extend/$UsnJrnl:$J` …) appear like any other file;
//! the sparse start of `$J` is a hole (reads zeros, does not count as allocated).
//!
//! Unallocated space ([`FileSystem::unallocated`]): the cluster bitmap `$Bitmap` (MFT record 6).

use super::util::{
    Index, MAX_DEPTH, RunList, RunReader, check_count, component, filetime, gaps, le16, le32, le64,
    path_name, read_vec, seek_pos, stream_component, sub, u8_at, utf16le, with_lost,
};
use super::{FileSystem, FreeSpace};
use crate::{BlockDevice, Entry, FN_NONE, ImageError, ReadSeek, Result};
use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;

mod journals;
mod logfile;
mod wof;

const FMT: &str = "ntfs";
const ROOT: u64 = 5;
/// MFT record of `$Bitmap` (cluster bitmap).
const BITMAP: u64 = 6;
/// MFT record of the `$Extend` directory.
const EXTEND: u64 = 11;
/// State of the files recovered from free MFT records.
const STATE: &str = "mft";
/// State for the slack of MFT records (remnants of earlier attributes, e.g. of a formerly
/// resident data stream): `[deleted]/mft-slack/<path>.mft-slack`.
const SLACK_STATE: &str = "mft-slack";
/// Minimum length of a readable string (ASCII or UTF-16LE) for a slack to be delivered;
/// shorter remnants (folder names like `2001`, `$I30`) are in almost every record and not a find.
const SLACK_MIN_TEXT: usize = 12;
/// Directory for deleted files without a resolvable parent path.
const ORPHAN: &str = "[orphan]";
/// First MFT record that is not reserved for system files.
const FIRST_USER: u64 = 24;
/// Upper limit for the number of unallocated ranges (heavily fragmented free space).
const MAX_FREE_RANGES: usize = 16_000_000;
const AT_STANDARD_INFORMATION: u32 = 0x10;
const AT_ATTRIBUTE_LIST: u32 = 0x20;
const AT_FILE_NAME: u32 = 0x30;
const AT_DATA: u32 = 0x80;
const AT_INDEX_ROOT: u32 = 0x90;
const AT_INDEX_ALLOCATION: u32 = 0xA0;
const AT_BITMAP: u32 = 0xB0;
const AT_REPARSE_POINT: u32 = 0xC0;
const AT_END: u32 = 0xFFFF_FFFF;
const FLAG_COMPRESSED: u16 = 0x0001;
const FLAG_ENCRYPTED: u16 = 0x4000;
const REF_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const MAX_ATTR_LIST: usize = 16 << 20;
const MAX_RUNS: usize = 4_000_000;
/// At most this many extension records are read per attribute list.
const MAX_LIST_REFS: usize = 4096;

pub(crate) fn detect(b: &[u8]) -> bool {
    b.get(3..11) == Some(b"NTFS    ")
}

#[derive(Clone)]
struct Attr {
    ty: u32,
    name: String,
    flags: u16,
    resident: Option<Vec<u8>>,
    // non-resident
    lowest_vcn: u64,
    runs: Vec<u8>,
    data_size: u64,
    init_size: u64,
    comp_unit: u8,
}

/// A run in clusters: (VCN, length, LCN or None for sparse).
type ClusterRun = (u64, u64, Option<u64>);

pub(crate) struct Ntfs {
    /// Evaluate `$UsnJrnl`, `$I30` slack and `$LogFile`.
    journals: bool,
    dev: Arc<dyn BlockDevice>,
    cluster: u64,
    record_size: u64,
    mft: RunReader,
    index: Index<Loc>,
    /// Unallocated clusters according to `$Bitmap`; `None` if the bitmap is unreadable.
    free: Option<FreeSpace>,
    /// Notes about skipped damaged areas (grouped and bounded).
    warnings: super::util::Damage,
}

/// Locator of a file: MFT record and stream.
#[derive(Clone)]
pub(crate) struct Loc {
    rec: u64,
    stream: String,
    /// Deleted files only.
    del: Option<DelStream>,
    /// Slack of MFT record `rec` (after the end of the attributes), not a data stream.
    slack: bool,
}

/// State of a stream of a deleted file.
#[derive(Clone, Copy)]
struct DelStream {
    /// Content recoverable (resident or all clusters free).
    ok: bool,
    /// Byte offset of the first cluster (uncompressed and non-resident only).
    offset: Option<u64>,
}

struct Node {
    seq: u16,
    is_dir: bool,
    names: Vec<(u64, u16, String)>,
    streams: Vec<(String, u64)>,
    times: [Option<i64>; 4],
    /// Sub-second parts of `times` (same order), as in [`Entry::millis`] (`ms + 1`, 0 = none).
    ms: [u16; 4],
    /// `$FILE_NAME` times in Unix milliseconds (same order as `times`: creation, modification,
    /// MFT change, access) of the first Win32/POSIX name (else the DOS name); [`FN_NONE`] for an
    /// absent one, all [`FN_NONE`] without a `$FILE_NAME` ([`Node::fn_get`]). Inline without
    /// `Option`s: every record of the volume is a `Node` while the MFT is read.
    fn_raw: [i64; 4],
    /// Creation time as FILETIME (0 = unknown), for matching against `$I30` slack.
    created: u64,
    skip: bool,
    /// `FILE_ATTRIBUTE_*` from `$STANDARD_INFORMATION` (0x20).
    attributes: Option<u32>,
}

impl Ntfs {
    pub(crate) fn open(dev: Arc<dyn BlockDevice>) -> Result<Ntfs> {
        Ntfs::open_with(dev, true)
    }

    /// Like [`Ntfs::open`]; without `journals`, `$UsnJrnl`, `$I30` slack and `$LogFile` are not
    /// read (views of shadow copies: only the allocated files count there).
    pub(crate) fn open_with(dev: Arc<dyn BlockDevice>, journals: bool) -> Result<Ntfs> {
        let mut fs = Ntfs::open_base(dev, journals, true)?;
        fs.index = Index::new(fs.walk()?);
        Ok(fs)
    }

    /// Opens the state of a shadow copy only for matching versions (ADR 0064): `select` sees
    /// every allocated file once and returns, for the ones needed, the entry under which it
    /// is to be listed; only those are known to the returned file system (`entries()`,
    /// `open()`, `allocated()`). The other entries are never built, so that a volume with
    /// millions of files does not hold a full index in memory per shadow copy. Deleted files
    /// of the old state, journals and unallocated space are omitted.
    ///
    /// The second value is `false` if two entries had the same path (damaged or unusual
    /// volume): `select` has then seen a path twice, and the caller must re-read with
    /// [`Ntfs::open_with`], where the first entry wins.
    pub(crate) fn open_selected(
        dev: Arc<dyn BlockDevice>,
        select: &mut dyn FnMut(&Entry) -> Option<Entry>,
    ) -> Result<(Ntfs, bool)> {
        let mut fs = Ntfs::open_base(dev, false, false)?;
        let (items, unique) = fs.walk_selected(select)?;
        fs.index = Index::new(items);
        Ok((fs, unique))
    }

    /// Hands over entries and locators (`entries()` is empty afterwards); reading then goes
    /// through [`Ntfs::open_loc`] and [`Ntfs::allocated_loc`]. For [`super::vss`], which keeps
    /// the current state and the versions from the shadow copies in one index – otherwise the
    /// list would be in memory twice.
    pub(crate) fn take_index(&mut self) -> Index<Loc> {
        std::mem::replace(&mut self.index, Index::new(Vec::new()))
    }

    /// Sets the entries again (counterpart of [`Ntfs::take_index`]).
    pub(crate) fn set_index(&mut self, items: Vec<(Entry, Loc)>) {
        self.index = Index::new(items);
    }

    /// Locator of a path from `entries()`.
    pub(crate) fn loc(&self, path: &str) -> Option<&Loc> {
        self.index.get(path).ok()
    }

    /// Boot sector, `$MFT` and – with `free` – the cluster bitmap; without entries.
    fn open_base(dev: Arc<dyn BlockDevice>, journals: bool, free: bool) -> Result<Ntfs> {
        let b = read_vec(dev.as_ref(), 0, 512, FMT)?;
        if !detect(&b) {
            return Err(ImageError::corrupt(FMT, "not an NTFS boot sector"));
        }
        let bps = le16(&b, 0x0B) as u64;
        let spc_raw = u8_at(&b, 0x0D);
        let spc = if spc_raw > 0x80 {
            1u64 << (256 - spc_raw as u32).min(31)
        } else {
            spc_raw as u64
        };
        if !matches!(bps, 256..=4096)
            || !bps.is_power_of_two()
            || spc == 0
            || !spc.is_power_of_two()
        {
            return Err(ImageError::corrupt(FMT, "invalid sector/cluster size"));
        }
        let cluster = bps * spc;
        if cluster > 1 << 21 {
            return Err(ImageError::corrupt(FMT, "cluster too large"));
        }
        let rec_raw = u8_at(&b, 0x40) as i8;
        let record_size = if rec_raw < 0 {
            1u64 << (-(rec_raw as i32)).min(20)
        } else {
            rec_raw as u64 * cluster
        };
        if !(256..=65536).contains(&record_size) || !record_size.is_power_of_two() {
            return Err(ImageError::corrupt(FMT, "invalid MFT record size"));
        }
        let mut fs = Ntfs {
            journals,
            dev: dev.clone(),
            cluster,
            record_size,
            mft: RunReader::new(dev.clone(), vec![], 0),
            index: Index::new(Vec::new()),
            free: None,
            warnings: super::util::Damage::default(),
        };
        // $MFT itself from record 0; if it is damaged, from the copy in $MFTMirr (0x38).
        let mut first_err = None;
        for (what, lcn) in [("$MFT", le64(&b, 0x30)), ("$MFTMirr", le64(&b, 0x38))] {
            match fs.mft_from_record0(lcn) {
                Ok(()) => {
                    if let Some(e) = first_err.take() {
                        fs.warn(format!("$MFT record 0 damaged ({e}), {what} used"));
                    }
                    break;
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        if free {
            let total_clusters = (le64(&b, 0x28) / spc).min(dev.size() / cluster);
            fs.free = fs.load_free(total_clusters);
        }
        Ok(fs)
    }

    /// Sets the reader for `$MFT` from record 0 at cluster `lcn` (including the attribute list).
    fn mft_from_record0(&mut self, lcn: u64) -> Result<()> {
        let off = lcn
            .checked_mul(self.cluster)
            .ok_or_else(|| ImageError::corrupt(FMT, "MFT position"))?;
        let rec0 = fixup(read_vec(
            self.dev.as_ref(),
            off,
            self.record_size as usize,
            FMT,
        )?)?;
        let mut attrs = parse_attrs(&rec0);
        self.mft = self.data_reader_with(&attrs, "", true)?;
        for _ in 0..4 {
            // Unreadable attribute list: the part from record 0 remains usable.
            let Ok(full) = self.with_list(0, attrs.clone(), false) else {
                self.warn("attribute list of $MFT unreadable".into());
                break;
            };
            if full.len() == attrs.len() {
                break;
            }
            let Ok(mft) = self.data_reader_with(&full, "", true) else {
                break;
            };
            attrs = full;
            self.mft = mft;
        }
        if self.mft.size() < self.record_size * 16 {
            return Err(ImageError::corrupt(FMT, "$MFT too small"));
        }
        Ok(())
    }

    fn warn(&self, msg: String) {
        self.warnings.plain(msg);
    }

    fn record(&self, n: u64) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; self.record_size as usize];
        let off = n
            .checked_mul(self.record_size)
            .ok_or_else(|| ImageError::corrupt(FMT, "MFT-Index"))?;
        self.mft.read_exact_at(off, &mut buf)?;
        fixup(buf)
    }

    /// Reads `$Bitmap` block by block and returns the unallocated ranges in bytes.
    fn load_free(&self, total_clusters: u64) -> Option<FreeSpace> {
        let rec = self.record(BITMAP).ok()?;
        if le16(&rec, 0x16) & 1 == 0 {
            return None;
        }
        let attrs = self.with_list(BITMAP, parse_attrs(&rec), false).ok()?;
        let rd = self.data_reader_plain(&attrs, "").ok()?;
        let bits = total_clusters.min(rd.size().saturating_mul(8));
        let bytes = bits.div_ceil(8);
        // Ranges in clusters: (first cluster, count).
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut start: Option<u64> = None;
        let mut buf = vec![0u8; 1 << 20];
        let mut pos = 0u64;
        while pos < bytes {
            let n = (bytes - pos).min(buf.len() as u64) as usize;
            rd.read_exact_at(pos, &mut buf[..n]).ok()?;
            for (i, &b) in buf[..n].iter().enumerate() {
                let first = (pos + i as u64) * 8;
                match b {
                    0 => {
                        start.get_or_insert(first);
                    }
                    0xFF => {
                        if let Some(s) = start.take() {
                            ranges.push((s, first - s));
                        }
                    }
                    _ => {
                        for bit in 0..8 {
                            let c = first + bit;
                            if b >> bit & 1 == 0 {
                                start.get_or_insert(c);
                            } else if let Some(s) = start.take() {
                                ranges.push((s, c - s));
                            }
                        }
                    }
                }
            }
            if ranges.len() > MAX_FREE_RANGES {
                return None;
            }
            pos += n as u64;
        }
        if let Some(s) = start {
            ranges.push((s, (bytes * 8).saturating_sub(s)));
        }
        let ranges = ranges
            .into_iter()
            .filter(|&(s, _)| s < bits)
            .map(|(s, l)| (s * self.cluster, l.min(bits - s) * self.cluster))
            .collect();
        Some(FreeSpace::new(
            u32::try_from(self.cluster).unwrap_or(u32::MAX),
            ranges,
            self.dev.size(),
        ))
    }

    /// State of stream `stream` of a deleted file: is the content still recoverable?
    fn deleted_stream(&self, attrs: &[Attr], stream: &str) -> DelStream {
        let lost = DelStream {
            ok: false,
            offset: None,
        };
        let ext: Vec<Attr> = attrs
            .iter()
            .filter(|a| a.ty == AT_DATA && a.name == stream)
            .cloned()
            .collect();
        if ext.iter().any(|a| a.resident.is_some()) {
            return DelStream {
                ok: true,
                offset: None,
            };
        }
        let (Some(free), Some(first)) = (&self.free, ext.iter().find(|a| a.lowest_vcn == 0)) else {
            return lost;
        };
        let Ok(runs) = self.cluster_runs(&ext) else {
            return lost;
        };
        let compressed = first.flags & FLAG_COMPRESSED != 0 && first.comp_unit > 0;
        let mut next = 0u64;
        let mut offset = None;
        for (vcn, len, lcn) in runs {
            // Gap in the run list: an extension record is missing.
            if vcn != next {
                return lost;
            }
            next = vcn.saturating_add(len);
            let Some(lcn) = lcn else { continue };
            let (Some(off), Some(bytes)) =
                (lcn.checked_mul(self.cluster), len.checked_mul(self.cluster))
            else {
                return lost;
            };
            if !free.contains(off, bytes) {
                return lost;
            }
            if vcn == 0 && !compressed {
                offset = Some(off);
            }
        }
        if next.saturating_mul(self.cluster) < first.init_size.min(first.data_size) {
            return lost;
        }
        DelStream { ok: true, offset }
    }

    /// Adds the attributes from its attribute list to those of a base record. With
    /// `free_only` (deleted files) only free extension records count: an allocated one now
    /// belongs to another file.
    fn with_list(&self, base: u64, attrs: Vec<Attr>, free_only: bool) -> Result<Vec<Attr>> {
        Ok(self.with_list_counted(base, attrs, free_only)?.0)
    }

    /// Like [`Ntfs::with_list`], also with the number of extension records that are missing
    /// (unreadable or no longer belonging to `base`).
    fn with_list_counted(
        &self,
        base: u64,
        mut attrs: Vec<Attr>,
        free_only: bool,
    ) -> Result<(Vec<Attr>, usize)> {
        let Some(list) = attrs.iter().find(|a| a.ty == AT_ATTRIBUTE_LIST).cloned() else {
            return Ok((attrs, 0));
        };
        let mut missing = 0;
        let data = match &list.resident {
            Some(v) => v.clone(),
            None => {
                if list.data_size > MAX_ATTR_LIST as u64 {
                    return Err(ImageError::corrupt(FMT, "attribute list too large"));
                }
                let r = self.nonresident(std::slice::from_ref(&list))?;
                let mut v = vec![0u8; list.data_size as usize];
                r.read_exact_at(0, &mut v)?;
                v
            }
        };
        let mut refs = Vec::new();
        let mut p = 0;
        while p + 0x1A <= data.len() {
            let len = le16(&data, p + 4) as usize;
            if len < 0x1A {
                break;
            }
            let rec = le64(&data, p + 0x10) & REF_MASK;
            if rec != base && !refs.contains(&rec) {
                refs.push(rec);
                // Upper limit already while collecting: otherwise `contains` is quadratic in the
                // list length
                if refs.len() >= MAX_LIST_REFS {
                    break;
                }
            }
            p += len;
        }
        for rec in refs {
            let Ok(r) = self.record(rec) else {
                missing += 1;
                continue;
            };
            if le64(&r, 0x20) & REF_MASK != base || (free_only && le16(&r, 0x16) & 1 != 0) {
                missing += 1;
                continue;
            }
            attrs.extend(
                parse_attrs(&r)
                    .into_iter()
                    .filter(|a| a.ty != AT_ATTRIBUTE_LIST),
            );
        }
        Ok((attrs, missing))
    }

    /// Combine the run lists of all extents of a non-resident attribute.
    fn cluster_runs(&self, extents: &[Attr]) -> Result<Vec<ClusterRun>> {
        let mut ext: Vec<&Attr> = extents.iter().collect();
        ext.sort_by_key(|a| a.lowest_vcn);
        let mut out = Vec::new();
        for a in ext {
            decode_runs(&a.runs, a.lowest_vcn, &mut out)?;
        }
        Ok(out)
    }

    /// Like [`Ntfs::cluster_runs`], but a broken run list only costs its remainder: the runs
    /// decoded up to that point are kept (for `$MFT`, whose loss would cost everything).
    fn cluster_runs_partial(&self, extents: &[Attr]) -> Vec<ClusterRun> {
        let mut ext: Vec<&Attr> = extents.iter().collect();
        ext.sort_by_key(|a| a.lowest_vcn);
        let mut out = Vec::new();
        for a in ext {
            if decode_runs(&a.runs, a.lowest_vcn, &mut out).is_err() {
                self.warn(format!(
                    "run list of $MFT damaged from VCN {}, remainder missing",
                    out.last().map_or(a.lowest_vcn, |r| r.0.saturating_add(r.1))
                ));
            }
        }
        out
    }

    fn nonresident(&self, extents: &[Attr]) -> Result<RunReader> {
        self.nonresident_with(extents, false)
    }

    /// `partial`: use broken run lists only up to the damaged spot (see
    /// [`Ntfs::cluster_runs_partial`]).
    fn nonresident_with(&self, extents: &[Attr], partial: bool) -> Result<RunReader> {
        let Some(first) = extents
            .iter()
            .find(|a| a.lowest_vcn == 0)
            .or(extents.first())
        else {
            return Err(ImageError::corrupt(FMT, "attribute without extents"));
        };
        let mut rl = RunList::new();
        let runs = if partial {
            self.cluster_runs_partial(extents)
        } else {
            self.cluster_runs(extents)?
        };
        for (vcn, len, lcn) in runs {
            let bytes = |c: u64| {
                c.checked_mul(self.cluster)
                    .ok_or_else(|| ImageError::corrupt(FMT, "run out of range"))
            };
            let phys = match lcn {
                Some(l) => Some(bytes(l)?),
                None => None,
            };
            rl.push(bytes(vcn)?, bytes(len)?, phys);
        }
        let runs = rl.finish(first.init_size.min(first.data_size));
        Ok(RunReader::new(self.dev.clone(), runs, first.data_size))
    }

    fn data_reader_plain(&self, attrs: &[Attr], stream: &str) -> Result<RunReader> {
        self.data_reader_with(attrs, stream, false)
    }

    fn data_reader_with(&self, attrs: &[Attr], stream: &str, partial: bool) -> Result<RunReader> {
        let ext: Vec<Attr> = attrs
            .iter()
            .filter(|a| a.ty == AT_DATA && a.name == stream)
            .cloned()
            .collect();
        if ext.is_empty() || ext.iter().any(|a| a.resident.is_some()) {
            return Err(ImageError::corrupt(
                FMT,
                "system file without non-resident $DATA",
            ));
        }
        self.nonresident_with(&ext, partial)
    }

    /// Walks the `$MFT` once and calls `f(number, record, free, attributes)` for every base
    /// record with valid fixups (the attributes including those from the attribute list).
    /// Extension records and never-used records are skipped. Returns the number of MFT
    /// records.
    fn scan_mft(&self, mut f: impl FnMut(u64, &[u8], bool, &[Attr]) -> Result<()>) -> Result<u64> {
        // An $MFT cannot be larger than the device (protection against a broken data_size).
        let total = (self.mft.size().min(self.dev.size()) / self.record_size).min(1 << 32);
        // Records with a signature but wrong fixups (incompletely written, damaged).
        let mut torn = 0u64;
        // Records that are neither a `FILE` record nor empty (zeros): overwritten with other
        // data or marked `BAAD` – the files they described are missing from the list.
        let mut garbage = 0u64;
        let chunk_recs = (1u64 << 20) / self.record_size;
        let mut buf = vec![0u8; (chunk_recs * self.record_size) as usize];
        let mut n = 0;
        while n < total {
            let count = chunk_recs.min(total - n);
            let len = (count * self.record_size) as usize;
            // Unreadable spots (run past the end of the device, I/O error) only cost the
            // affected records: they stay zeros and fail the signature check.
            let bad = self.mft.read_lossy(n * self.record_size, &mut buf[..len]);
            if bad > 0 {
                self.warnings.note("$MFT records not (fully) readable", || {
                    format!("{} from no. {n}", bad.div_ceil(self.record_size).min(count))
                });
            }
            let rs = self.record_size as usize;
            for (i, rec) in buf[..len].chunks_exact_mut(rs).enumerate() {
                let rec_no = n + i as u64;
                // In place: the chunk buffer is read anew for the next chunk anyway. A failed
                // fixup leaves the signature untouched.
                if fixup_in_place(rec, b"FILE").is_err() {
                    if rec.starts_with(b"FILE") {
                        torn += 1;
                    } else if rec.iter().any(|&b| b != 0) {
                        garbage += 1;
                    }
                    continue;
                }
                let rec = &*rec;
                let flags = le16(rec, 0x16);
                if le64(rec, 0x20) & REF_MASK != 0 {
                    continue; // extension record
                }
                let free = flags & 1 == 0;
                let attrs = parse_attrs(rec);
                // Never-used records (freshly formatted) have no attributes.
                if free && attrs.is_empty() {
                    continue;
                }
                // Unreadable attribute list: the attributes of the base record (name, times)
                // remain.
                let attrs = if attrs.iter().any(|a| a.ty == AT_ATTRIBUTE_LIST) {
                    let (full, missing) = match self.with_list_counted(rec_no, attrs.clone(), free)
                    {
                        Ok((full, missing)) => (full, missing > 0),
                        Err(_) => (attrs, true),
                    };
                    if missing && !free {
                        self.warnings.note(
                            "allocated file with unreadable extension records, names, streams or parts of the content are missing",
                            || format!("MFT record {rec_no}"),
                        );
                    }
                    full
                } else {
                    attrs
                };
                f(rec_no, rec, free, &attrs)?;
            }
            n += count;
        }
        if torn > 0 {
            self.warn(format!("$MFT: {torn} records with invalid fixups skipped"));
        }
        if garbage > 0 {
            self.warn(format!(
                "$MFT: {garbage} records overwritten or damaged (no FILE signature) – files are missing"
            ));
        }
        Ok(total)
    }

    fn walk(&self) -> Result<Vec<(Entry, Loc)>> {
        let mut nodes: HashMap<u64, Node> = HashMap::new();
        // Free records (deleted files and directories) with the state of their streams.
        let mut dead: HashMap<u64, (Node, Vec<DelStream>)> = HashMap::new();
        // Directory indexes and `$UsnJrnl:$J` for the journal sources.
        let mut sources = journals::Sources::default();
        // Allocated records with readable text in the slack (number, length of the slack).
        let mut slack_recs: Vec<(u64, u64)> = Vec::new();
        let total = self.scan_mft(|rec_no, rec, free, attrs| {
            let nd = node(rec, attrs);
            if self.journals && !free && slack_text(record_slack(rec)) {
                slack_recs.push((rec_no, record_slack(rec).len() as u64));
            }
            // Only the journal sources need the directory indexes.
            if self.journals {
                sources.collect(rec_no, &nd, free, attrs);
            }
            if free {
                let state = nd
                    .streams
                    .iter()
                    .map(|(s, _)| self.deleted_stream(attrs, s))
                    .collect();
                dead.insert(rec_no, (nd, state));
            } else {
                nodes.insert(rec_no, nd);
            }
            check_count(nodes.len() + dead.len(), FMT)
        })?;
        let mut dir_paths: HashMap<u64, Option<(String, usize)>> = HashMap::new();
        dir_paths.insert(ROOT, Some((String::new(), 0)));
        // Room for all allocated records at once and afterwards in small steps (hard links,
        // named streams, deleted files): with the usual doubling the list would sit in memory
        // with twice the capacity.
        let mut out = Vec::with_capacity(nodes.len());
        let mut recs: Vec<&u64> = nodes.keys().collect();
        recs.sort();
        for &rec in recs {
            let Some(nd) = nodes.get(&rec) else { continue };
            live_entries(
                rec,
                nd,
                &nodes,
                &mut dir_paths,
                &self.warnings,
                &mut |e, loc| {
                    if out.len() == out.capacity() {
                        out.reserve_exact(out.len() / 8 + 1024);
                    }
                    out.push((e, loc));
                    check_count(out.len(), FMT)
                },
            )?;
        }
        out.reserve_exact(dead.len() + slack_recs.len());
        for (rec, len) in slack_recs {
            let Some(nd) = nodes.get(&rec) else { continue };
            let base = if rec == ROOT {
                Some("[root]".to_string())
            } else {
                nd.names.iter().find_map(|(parent, pseq, name)| {
                    dir_path(&nodes, &mut dir_paths, *parent, *pseq)
                        .map(|pp| super::util::join(&pp, name))
                })
            };
            let base = base.unwrap_or_else(|| format!("{ORPHAN}/inode-{rec}"));
            let mut e = Entry::deleted(SLACK_STATE, &format!("{base}.mft-slack"), len);
            e.inode = Some(rec.to_string());
            out.push((
                e,
                Loc {
                    rec,
                    stream: String::new(),
                    del: None,
                    slack: true,
                },
            ));
            check_count(out.len(), FMT)?;
        }
        self.walk_deleted(&nodes, &mut dir_paths, &dead, &mut out)?;
        let mft = journals::Mft {
            nodes: &nodes,
            dead: &dead,
            total,
        };
        if self.journals {
            self.walk_journals(&mft, &mut dir_paths, &sources, &mut out)?;
        }
        Ok(out)
    }

    /// Like the part of [`Ntfs::walk`] for allocated files, but without collecting the
    /// entries: `select` sees each one, only the chosen ones are kept (see
    /// [`Ntfs::open_selected`]). What stays in memory are the directories and one packed set
    /// per file ([`Packed`]) instead of a `Node`, an `Entry` and an index entry. The second
    /// value says whether all paths were distinct (checked via 64-bit hashes: an accidentally
    /// equal hash counts as a duplicate and only costs the detour via the full reader).
    fn walk_selected(
        &self,
        select: &mut dyn FnMut(&Entry) -> Option<Entry>,
    ) -> Result<(Vec<(Entry, Loc)>, bool)> {
        use std::hash::BuildHasher;
        let mut dirs: HashMap<u64, Node> = HashMap::new();
        let mut files = Packed::default();
        // Number of records that `walk` would hold in `nodes` and `dead` (same upper limit).
        let mut seen = 0usize;
        self.scan_mft(|rec_no, rec, free, attrs| {
            seen += 1;
            check_count(seen, FMT)?;
            if free {
                return Ok(());
            }
            let nd = node(rec, attrs);
            if nd.is_dir {
                dirs.insert(rec_no, nd);
            } else if !nd.skip && !nd.streams.is_empty() {
                files.push(rec_no, &nd);
            }
            Ok(())
        })?;
        let mut dir_paths: HashMap<u64, Option<(String, usize)>> = HashMap::new();
        dir_paths.insert(ROOT, Some((String::new(), 0)));
        let hasher = std::collections::hash_map::RandomState::new();
        let mut hashes: Vec<u64> = Vec::new();
        let mut kept = Vec::new();
        let mut emit = |e: Entry, loc: Loc| -> Result<()> {
            hashes.push(hasher.hash_one(&e.path));
            check_count(hashes.len(), FMT)?;
            if let Some(keep) = select(&e) {
                kept.push((keep, loc));
            }
            Ok(())
        };
        // Directories only deliver their named streams.
        for (&rec, nd) in &dirs {
            live_entries(rec, nd, &dirs, &mut dir_paths, &self.warnings, &mut emit)?;
        }
        files.for_each(|rec, nd| {
            live_entries(rec, &nd, &dirs, &mut dir_paths, &self.warnings, &mut emit)
        })?;
        hashes.sort_unstable();
        let unique = hashes.windows(2).all(|w| w[0] != w[1]);
        Ok((kept, unique))
    }

    /// Appends the files from free MFT records as `[deleted]/mft/…`.
    fn walk_deleted(
        &self,
        nodes: &HashMap<u64, Node>,
        dir_paths: &mut HashMap<u64, Option<(String, usize)>>,
        dead: &HashMap<u64, (Node, Vec<DelStream>)>,
        out: &mut Vec<(Entry, Loc)>,
    ) -> Result<()> {
        let mut memo: HashMap<u64, (String, usize)> = HashMap::new();
        // Path (without stream) → MFT record that occupies it.
        let mut taken: HashMap<String, u64> = HashMap::new();
        let mut recs: Vec<&u64> = dead.keys().collect();
        recs.sort();
        for &rec in recs {
            let Some((nd, state)) = dead.get(&rec) else {
                continue;
            };
            if nd.skip || nd.streams.is_empty() {
                continue;
            }
            let mut paths: Vec<String> = nd
                .names
                .iter()
                .map(|(parent, pseq, name)| {
                    let dir = deleted_dir_path(nodes, dir_paths, dead, &mut memo, *parent, *pseq);
                    super::util::join(&dir, name)
                })
                .collect();
            if paths.is_empty() {
                paths.push(format!("{ORPHAN}/inode-{rec}"));
            }
            for p in paths {
                // Two deleted files with the same path: the later one gets the record number in
                // its state (`[deleted]/mft#<rec>/…`), the path stays the original one.
                let disc = match taken.get(&p) {
                    Some(&r) if r != rec => Some(rec.to_string()),
                    _ => None,
                };
                let slot = match &disc {
                    Some(d) => format!("{p}{}{d}", crate::STATE_DISC),
                    None => p.clone(),
                };
                if taken.get(&slot).is_some_and(|&r| r != rec) {
                    continue;
                }
                taken.insert(slot, rec);
                for ((stream, size), st) in nd.streams.iter().zip(state) {
                    let path = match (stream.is_empty(), nd.is_dir) {
                        (true, true) => continue,
                        (true, false) => p.clone(),
                        (false, _) => match stream_component(stream.clone()) {
                            Some(s) => format!("{p}:{s}"),
                            None => continue,
                        },
                    };
                    let mut e = Entry::deleted_in(
                        STATE,
                        disc.as_deref(),
                        &path,
                        if st.ok { *size } else { 0 },
                    );
                    // Content lost (clusters reused): keep the size from the MFT record.
                    e.recorded_size = (!st.ok && *size > 0).then_some(*size);
                    set_times(&mut e, nd);
                    e.inode = Some(rec.to_string());
                    e.attributes = nd.attributes;
                    e.stream = (!stream.is_empty()).then(|| stream.clone());
                    out.push((
                        e,
                        Loc {
                            rec,
                            stream: stream.clone(),
                            del: Some(*st),
                            slack: false,
                        },
                    ));
                    check_count(out.len(), FMT)?;
                }
            }
        }
        Ok(())
    }

    fn open_stream(&self, rec: u64, stream: &str, deleted: bool) -> Result<Box<dyn ReadSeek + '_>> {
        let r = self.record(rec)?;
        let attrs = self.with_list(rec, parse_attrs(&r), deleted)?;
        // WOF-compressed (ADR 0038): the main stream is an empty sparse attribute, the data lies
        // compressed in `WofCompressedData`.
        if stream.is_empty()
            && let Some(alg) = wof_algorithm(&attrs)
            && attrs
                .iter()
                .any(|a| a.ty == AT_DATA && a.name == wof::STREAM)
        {
            let size = attrs
                .iter()
                .find(|a| {
                    a.ty == AT_DATA
                        && a.name.is_empty()
                        && (a.lowest_vcn == 0 || a.resident.is_some())
                })
                .map_or(0, |a| a.data_size);
            let src = self.stream_reader(rec, attrs.clone(), wof::STREAM)?;
            return Ok(Box::new(wof::WofReader::new(src, alg, size)?));
        }
        self.stream_reader(rec, attrs, stream)
    }

    fn stream_reader(
        &self,
        rec: u64,
        attrs: Vec<Attr>,
        stream: &str,
    ) -> Result<Box<dyn ReadSeek + '_>> {
        let ext: Vec<Attr> = attrs
            .into_iter()
            .filter(|a| a.ty == AT_DATA && a.name == stream)
            .collect();
        let Some(first) = ext
            .iter()
            .find(|a| a.lowest_vcn == 0 || a.resident.is_some())
        else {
            return Err(ImageError::corrupt(FMT, "$DATA missing"));
        };
        if first.flags & FLAG_ENCRYPTED != 0 {
            return Err(ImageError::Encrypted(format!(
                "NTFS EFS file (MFT record {rec})"
            )));
        }
        if let Some(v) = &first.resident {
            return Ok(Box::new(Cursor::new(v.clone())));
        }
        if first.flags & FLAG_COMPRESSED != 0 && first.comp_unit > 0 {
            if first.comp_unit > 8 || (self.cluster << first.comp_unit) > 4 << 20 {
                return Err(ImageError::corrupt(FMT, "invalid compression unit"));
            }
            let runs = self.cluster_runs(&ext)?;
            let init = first.init_size.min(first.data_size);
            // Holes are runs without LCN; a gap in the run list is a missing extension record.
            let mut covered = RunList::new();
            for &(vcn, len, _) in &runs {
                covered.push(
                    vcn.saturating_mul(self.cluster),
                    len.saturating_mul(self.cluster),
                    None,
                );
            }
            let lost = gaps(&covered.finish(init), init);
            let r = Compressed {
                dev: self.dev.clone(),
                runs,
                cluster: self.cluster,
                unit_clusters: 1 << first.comp_unit,
                size: first.data_size,
                init,
                pos: 0,
                cache: None,
            };
            return Ok(with_lost(Box::new(r), "ntfs", lost));
        }
        let r = self.nonresident(&ext)?;
        // As above; behind the initialized length zeros are the content.
        let lost = gaps(r.runs(), first.init_size.min(first.data_size));
        Ok(with_lost(Box::new(r), "ntfs", lost))
    }
}

/// WOF algorithm from a resident `$REPARSE_POINT` (None: not WOF, or WIM provider).
fn wof_algorithm(attrs: &[Attr]) -> Option<u32> {
    attrs
        .iter()
        .filter(|a| a.ty == AT_REPARSE_POINT)
        .find_map(|a| wof::algorithm(a.resident.as_deref()?))
}

/// Slack of an MFT record (after applying fixups): everything after the used length (0x18).
fn record_slack(rec: &[u8]) -> &[u8] {
    let used = (le32(rec, 0x18) as usize).clamp(0x30, rec.len());
    &rec[used..]
}

/// Does slack `b` contain free text? It looks for readable strings of at least
/// [`SLACK_MIN_TEXT`] characters, as ASCII or UTF-16LE. On real systems the slack almost always
/// consists of remnants of file names (`$FILE_NAME`, index entries) and EA names
/// (`$KERNEL.PURGE.…`); these do not count:
/// - UTF-16 with a length byte and namespace (0–3) directly before it: `$FILE_NAME` structure;
/// - ASCII with a length byte three bytes before it: name of an EA entry;
/// - strings without a space or line break, or shaped like a file name.
fn slack_text(b: &[u8]) -> bool {
    let printable = |c: u8| (0x20..0x7f).contains(&c) || matches!(c, b'\t' | b'\n' | b'\r');
    // ASCII
    let mut i = 0;
    while i < b.len() {
        if !printable(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && printable(b[i]) {
            i += 1;
        }
        let len = i - start;
        let ea_name = start >= 3 && usize::from(b[start - 3]) == len;
        if len >= SLACK_MIN_TEXT && !ea_name && free_text(&String::from_utf8_lossy(&b[start..i])) {
            return true;
        }
    }
    // UTF-16LE, both alignments
    for align in 0..2 {
        let mut i = align;
        while i + 1 < b.len() {
            if !(b[i + 1] == 0 && printable(b[i])) {
                i += 2;
                continue;
            }
            let start = i;
            let mut text = String::new();
            while i + 1 < b.len() && b[i + 1] == 0 && printable(b[i]) {
                text.push(char::from(b[i]));
                i += 2;
            }
            let n = text.len();
            let file_name =
                start >= 2 && b[start - 1] <= 3 && usize::from(b[start - 2]).abs_diff(n) <= 1;
            if n >= SLACK_MIN_TEXT && !file_name && free_text(&text) {
                return true;
            }
        }
    }
    false
}

/// Free text rather than a name: contains a space or line break, and not every part between
/// control characters is shaped like a file name (`Name with spaces.ext`).
fn free_text(t: &str) -> bool {
    let t = t.trim_matches(|c: char| c.is_ascii_whitespace());
    if t.len() < SLACK_MIN_TEXT || !t.contains([' ', '\n']) {
        return false;
    }
    let file_name = |p: &str| {
        let p = p.trim();
        p.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty()
                && (1..=16).contains(&ext.len())
                && ext.bytes().all(|c| c.is_ascii_alphanumeric())
                && !p.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        })
    };
    !t.split(['\r', '\n', '\t'])
        .all(|p| p.trim().len() < 4 || file_name(p))
}

fn fixup(rec: Vec<u8>) -> Result<Vec<u8>> {
    fixup_sig(rec, b"FILE")
}

/// Applies the update sequence fixups (stride 512 bytes); `sig` is the expected signature
/// (`FILE`, `INDX`, `RSTR`, `RCRD`).
fn fixup_sig(mut rec: Vec<u8>, sig: &[u8; 4]) -> Result<Vec<u8>> {
    fixup_in_place(&mut rec, sig)?;
    Ok(rec)
}

/// Like [`fixup_sig`], in place (no copy per record when scanning the `$MFT`). On an error the
/// record may be partly fixed up already.
fn fixup_in_place(rec: &mut [u8], sig: &[u8; 4]) -> Result<()> {
    if rec.get(0..4) != Some(sig) {
        return Err(ImageError::corrupt(
            FMT,
            format!("record without {} signature", String::from_utf8_lossy(sig)),
        ));
    }
    let usa_ofs = le16(rec, 4) as usize;
    let usa_count = le16(rec, 6) as usize;
    if usa_count == 0 || usa_count - 1 != rec.len() / 512 || usa_ofs + usa_count * 2 > rec.len() {
        return Err(ImageError::corrupt(FMT, "invalid update sequence"));
    }
    let usn = le16(rec, usa_ofs);
    for i in 1..usa_count {
        let end = i * 512 - 2;
        if le16(rec, end) != usn {
            return Err(ImageError::corrupt(
                FMT,
                "fixup mismatch (incomplete write)",
            ));
        }
        let fix = le16(rec, usa_ofs + i * 2).to_le_bytes();
        rec[end] = fix[0];
        rec[end + 1] = fix[1];
    }
    Ok(())
}

fn parse_attrs(rec: &[u8]) -> Vec<Attr> {
    let mut out = Vec::new();
    let mut p = le16(rec, 0x14) as usize;
    let used = (le32(rec, 0x18) as usize).min(rec.len());
    for _ in 0..1024 {
        if p + 16 > used {
            break;
        }
        let ty = le32(rec, p);
        let len = le32(rec, p + 4) as usize;
        if ty == AT_END || len < 16 || p + len > used {
            break;
        }
        let a = &rec[p..p + len];
        let name_len = u8_at(a, 9) as usize;
        let name = utf16le(sub(a, le16(a, 0x0A) as usize, name_len * 2));
        let flags = le16(a, 0x0C);
        let mut attr = Attr {
            ty,
            name,
            flags,
            resident: None,
            lowest_vcn: 0,
            runs: Vec::new(),
            data_size: 0,
            init_size: 0,
            comp_unit: 0,
        };
        if u8_at(a, 8) == 0 {
            let vlen = le32(a, 0x10) as usize;
            let voff = le16(a, 0x14) as usize;
            let v = sub(a, voff, vlen);
            if v.len() != vlen {
                p += len;
                continue;
            }
            attr.resident = Some(v.to_vec());
            attr.data_size = vlen as u64;
            attr.init_size = vlen as u64;
        } else {
            attr.lowest_vcn = le64(a, 0x10);
            let mp = le16(a, 0x20) as usize;
            attr.runs = a.get(mp..).unwrap_or(&[]).to_vec();
            attr.comp_unit = u8_at(a, 0x22);
            attr.data_size = le64(a, 0x30);
            attr.init_size = le64(a, 0x38);
            // The first extent carries the allocated size, which is never smaller than the
            // data size: a larger value is damage (e.g. a bit flip), and a huge bogus size
            // would make hashing the file read zeros for ages.
            if attr.lowest_vcn == 0 {
                attr.data_size = attr.data_size.min(le64(a, 0x28));
            }
        }
        out.push(attr);
        p += len;
    }
    out
}

/// Decodes a run list (mapping pairs) starting at `vcn`.
fn decode_runs(b: &[u8], mut vcn: u64, out: &mut Vec<ClusterRun>) -> Result<()> {
    let mut p = 0;
    let mut lcn: i64 = 0;
    while p < b.len() && b[p] != 0 {
        let h = b[p];
        let ls = (h & 0xF) as usize;
        let os = (h >> 4) as usize;
        if ls == 0 || ls > 8 || os > 8 || p + 1 + ls + os > b.len() {
            return Err(ImageError::corrupt(FMT, "invalid run list"));
        }
        let mut len = 0u64;
        for i in 0..ls {
            len |= (b[p + 1 + i] as u64) << (8 * i);
        }
        let target = if os == 0 {
            None
        } else {
            let mut off = 0i64;
            for i in 0..os {
                off |= (b[p + 1 + ls + i] as i64) << (8 * i);
            }
            if os < 8 && b[p + ls + os] & 0x80 != 0 {
                off -= 1i64 << (8 * os);
            }
            lcn = lcn
                .checked_add(off)
                .ok_or_else(|| ImageError::corrupt(FMT, "LCN overflow"))?;
            if lcn < 0 {
                return Err(ImageError::corrupt(FMT, "negative LCN"));
            }
            Some(lcn as u64)
        };
        if len > 1 << 40 || out.len() >= MAX_RUNS {
            return Err(ImageError::corrupt(FMT, "run list too large"));
        }
        out.push((vcn, len, target));
        vcn = vcn
            .checked_add(len)
            .ok_or_else(|| ImageError::corrupt(FMT, "VCN overflow"))?;
        p += 1 + ls + os;
    }
    Ok(())
}

fn node(rec: &[u8], attrs: &[Attr]) -> Node {
    let mut nd = Node {
        seq: le16(rec, 0x10),
        is_dir: le16(rec, 0x16) & 2 != 0,
        // Almost every record has one name and one stream: room for exactly one instead of the
        // four that `Vec` allocates on the first `push` (the nodes of all records are in memory
        // during the walk).
        names: Vec::with_capacity(1),
        streams: Vec::with_capacity(1),
        times: [None; 4],
        ms: [0; 4],
        fn_raw: [FN_NONE; 4],
        created: 0,
        skip: false,
        attributes: None,
    };
    let mut dos = Vec::new();
    // The `$FILE_NAME` times came from a DOS name (8.3) and may still be replaced by a long name's.
    let mut fn_dos = false;
    // FILE_ATTRIBUTE_SYSTEM from $STANDARD_INFORMATION
    let sys = attrs
        .iter()
        .find(|a| a.ty == AT_STANDARD_INFORMATION)
        .and_then(|a| a.resident.as_deref())
        .is_some_and(|v| le32(v, 0x20) & 0x4 != 0);
    for a in attrs {
        let Some(v) = &a.resident else {
            if a.ty == AT_DATA && a.lowest_vcn == 0 && !nd.streams.iter().any(|(n, _)| n == &a.name)
            {
                nd.streams.push((a.name.clone(), a.data_size));
            }
            continue;
        };
        match a.ty {
            AT_STANDARD_INFORMATION => {
                if v.len() >= 0x24 {
                    nd.attributes = Some(le32(v, 0x20));
                }
                nd.created = le64(v, 0);
                let raw = [le64(v, 0), le64(v, 8), le64(v, 0x10), le64(v, 0x18)];
                nd.times = raw.map(filetime);
                nd.ms = raw.map(filetime_ms_part);
            }
            AT_FILE_NAME => {
                let parent = le64(v, 0);
                let len = u8_at(v, 0x40) as usize;
                let ns = u8_at(v, 0x41);
                let name = utf16le(sub(v, 0x42, len * 2));
                let name = if le16(rec, 0x16) & 1 != 0 {
                    path_name(name)
                } else {
                    component(name)
                };
                // `.` (name of the root directory) is dropped too: the root is recognised by its
                // record number, and another record named `.` would yield the path `.`.
                let Some(name) = name else {
                    continue;
                };
                if v.len() >= 0x28 && (nd.fn_get().is_none() || (fn_dos && ns != 2)) {
                    nd.fn_set(Some([8, 0x10, 0x18, 0x20].map(|o| filetime_ms(le64(v, o)))));
                    fn_dos = ns == 2;
                }
                let item = (parent & REF_MASK, (parent >> 48) as u16, name);
                let list = if ns == 2 { &mut dos } else { &mut nd.names };
                if !list.contains(&item) {
                    list.push(item);
                }
                if nd.times.iter().all(Option::is_none) {
                    nd.created = le64(v, 8);
                    let raw = [le64(v, 8), le64(v, 0x10), le64(v, 0x18), le64(v, 0x20)];
                    nd.times = raw.map(filetime);
                    nd.ms = raw.map(filetime_ms_part);
                }
            }
            AT_DATA => {
                // Interix symlinks/devices (ntfs-3g, SFU): resident system file with signature
                if a.name.is_empty()
                    && sys
                    && [b"IntxLNK\x01", b"IntxCHR\0", b"IntxBLK\0"]
                        .iter()
                        .any(|m| v.starts_with(*m))
                {
                    nd.skip = true;
                }
                if !nd.streams.iter().any(|(n, _)| n == &a.name) {
                    nd.streams.push((a.name.clone(), v.len() as u64));
                }
            }
            AT_REPARSE_POINT => {
                let tag = le32(v, 0);
                // Symlink and junction/mount point: do not follow
                if tag == 0xA000_000C || tag == 0xA000_0003 {
                    nd.skip = true;
                }
            }
            _ => {}
        }
    }
    if nd.names.is_empty() {
        nd.names = dos;
    }
    nd
}

/// FILETIME (100 ns since 1601) to Unix milliseconds; `None` for 0 (unset).
fn filetime_ms(ft: u64) -> Option<i64> {
    (ft != 0).then(|| (ft / 10_000) as i64 - 11_644_473_600_000)
}

/// Sub-second part of a FILETIME in the encoding of [`Entry::millis`] (`ms + 1`, 0 = unset).
fn filetime_ms_part(ft: u64) -> u16 {
    if ft == 0 {
        0
    } else {
        (ft % 10_000_000 / 10_000) as u16 + 1
    }
}

/// `$FILE_NAME` times without `Option`s ([`Node::fn_raw`]).
fn fn_pack(t: Option<[Option<i64>; 4]>) -> [i64; 4] {
    t.map_or([FN_NONE; 4], |t| t.map(|x| x.unwrap_or(FN_NONE)))
}

impl Node {
    /// The `$FILE_NAME` times (MFT order); `None` without a `$FILE_NAME`.
    fn fn_get(&self) -> Option<[Option<i64>; 4]> {
        (self.fn_raw != [FN_NONE; 4]).then(|| self.fn_raw.map(|x| (x != FN_NONE).then_some(x)))
    }

    fn fn_set(&mut self, t: Option<[Option<i64>; 4]>) {
        self.fn_raw = fn_pack(t);
    }
}

/// `$STANDARD_INFORMATION` time `i` (MFT order) of a node in Unix milliseconds, 0 if absent:
/// the base of the packed `$FILE_NAME` times.
fn si_ms(times: &[Option<i64>; 4], ms: &[u16; 4], i: usize) -> i64 {
    times[i].map_or(0, |t| {
        t.wrapping_mul(1000)
            .wrapping_add(i64::from(ms[i].saturating_sub(1)))
    })
}

/// Copies the `$STANDARD_INFORMATION` times (with milliseconds) and the `$FILE_NAME` times of
/// a record into an entry. `Node` keeps them in MFT order (creation, modification, MFT change,
/// access); the entry in MACB order.
fn set_times(e: &mut Entry, nd: &Node) {
    [e.btime, e.mtime, e.ctime, e.atime] = nd.times;
    let [b, m, c, a] = nd.ms;
    e.millis = [m, c, a, b];
    e.set_fn_times(nd.fn_get().map(|[b, m, c, a]| [m, c, a, b]));
}

/// Entries of the allocated file `rec`: one per name and data stream (directories only with
/// their named streams). `dirs` must contain all allocated directories; other records in it
/// do no harm. A file none of whose folders can be resolved (folder record destroyed) is still
/// allocated: it is listed under [`ORPHAN`] and noted in `damage`.
fn live_entries(
    rec: u64,
    nd: &Node,
    dirs: &HashMap<u64, Node>,
    dir_paths: &mut HashMap<u64, Option<(String, usize)>>,
    damage: &super::util::Damage,
    emit: &mut dyn FnMut(Entry, Loc) -> Result<()>,
) -> Result<()> {
    if nd.skip {
        return Ok(());
    }
    let mut paths = Vec::new();
    if rec == ROOT {
        paths.push(String::new());
    } else {
        for (parent, pseq, name) in &nd.names {
            if let Some(pp) = dir_path(dirs, dir_paths, *parent, *pseq) {
                paths.push(super::util::join(&pp, name));
            }
        }
        // The reserved records below 24 have no name on a healthy volume.
        let listed = |(s, _): &(String, u64)| !nd.is_dir || !s.is_empty();
        if paths.is_empty()
            && (rec >= FIRST_USER || !nd.names.is_empty())
            && nd.streams.iter().any(listed)
        {
            let p = orphan_path(rec, nd, dirs);
            damage.note(
                "allocated file whose folder is lost, listed under [orphan]/",
                || p.clone(),
            );
            paths.push(p);
        }
    }
    for p in paths {
        for (stream, size) in &nd.streams {
            // Stream names come from the image: `/` or `..` in them would yield path segments.
            // Streams of the root directory have no name in front (`:stream`).
            let path = match (stream.is_empty(), nd.is_dir) {
                (true, true) => continue,
                (true, false) => p.clone(),
                (false, _) => match stream_component(stream.clone()) {
                    Some(s) => format!("{p}:{s}"),
                    None => continue,
                },
            };
            let mut e = Entry::new(path, *size);
            set_times(&mut e, nd);
            e.inode = Some(rec.to_string());
            e.attributes = nd.attributes;
            e.stream = (!stream.is_empty()).then(|| stream.clone());
            emit(
                e,
                Loc {
                    rec,
                    stream: stream.clone(),
                    del: None,
                    slack: false,
                },
            )?;
        }
    }
    Ok(())
}

/// Allocated files of an MFT walk, densely packed: per file number, times, attributes, names
/// (parent reference and name) and data streams (name and size) – what [`live_entries`]
/// needs, in about 70 bytes instead of a `Node` with its individual allocations. In chunks of
/// 1 MiB so that growing never copies the whole set.
#[derive(Default)]
struct Packed {
    chunks: Vec<Vec<u8>>,
}

impl Packed {
    const CHUNK: usize = 1 << 20;

    fn push(&mut self, rec: u64, nd: &Node) {
        fn num(b: &mut Vec<u8>, mut v: u64) {
            while v >= 0x80 {
                b.push(v as u8 | 0x80);
                v >>= 7;
            }
            b.push(v as u8);
        }
        fn text(b: &mut Vec<u8>, s: &str) {
            num(b, s.len() as u64);
            b.extend_from_slice(s.as_bytes());
        }
        let need = 80
            + nd.names.iter().map(|n| 24 + n.2.len()).sum::<usize>()
            + nd.streams.iter().map(|s| 24 + s.0.len()).sum::<usize>();
        if self
            .chunks
            .last()
            .is_none_or(|c| c.capacity() - c.len() < need)
        {
            self.chunks.push(Vec::with_capacity(need.max(Self::CHUNK)));
        }
        let Some(b) = self.chunks.last_mut() else {
            return;
        };
        num(b, rec);
        let mut mask = 0u8;
        for (i, t) in nd.times.iter().enumerate() {
            mask |= u8::from(t.is_some()) << i;
        }
        mask |= u8::from(nd.attributes.is_some()) << 4;
        mask |= u8::from(nd.ms != [0; 4]) << 5;
        mask |= u8::from(nd.fn_get().is_some()) << 6;
        b.push(mask);
        for t in nd.times.iter().flatten() {
            b.extend_from_slice(&t.to_le_bytes());
        }
        if let Some(a) = nd.attributes {
            b.extend_from_slice(&a.to_le_bytes());
        }
        // Compact (memory per file, ADR 0088 addendum): sub-second parts as varints, `$FILE_NAME`
        // times as zigzag varint differences from the `$STANDARD_INFORMATION` time of the same
        // slot (usually 0 or small).
        if nd.ms != [0; 4] {
            for m in nd.ms {
                num(b, u64::from(m));
            }
        }
        if let Some(f) = &nd.fn_get() {
            let mut fmask = 0u8;
            for (i, t) in f.iter().enumerate() {
                fmask |= u8::from(t.is_some()) << i;
            }
            b.push(fmask);
            for (i, t) in f.iter().enumerate() {
                if let Some(t) = t {
                    let d = t.wrapping_sub(si_ms(&nd.times, &nd.ms, i));
                    num(b, ((d << 1) ^ (d >> 63)) as u64);
                }
            }
        }
        num(b, nd.names.len() as u64);
        for (parent, pseq, name) in &nd.names {
            num(b, *parent);
            b.extend_from_slice(&pseq.to_le_bytes());
            text(b, name);
        }
        num(b, nd.streams.len() as u64);
        for (name, size) in &nd.streams {
            text(b, name);
            num(b, *size);
        }
    }

    /// Calls `f` per file in the order of [`Packed::push`]. The `Node` only carries what was
    /// packed: sequence number and creation time (FILETIME) are missing, `is_dir` and `skip`
    /// are `false`.
    fn for_each(&self, mut f: impl FnMut(u64, Node) -> Result<()>) -> Result<()> {
        struct Cur<'a>(&'a [u8]);
        impl<'a> Cur<'a> {
            fn take(&mut self, n: usize) -> &'a [u8] {
                let (a, b) = self.0.split_at(n.min(self.0.len()));
                self.0 = b;
                a
            }
            fn num(&mut self) -> u64 {
                let mut v = 0u64;
                for shift in (0..64).step_by(7) {
                    let Some(&c) = self.take(1).first() else {
                        break;
                    };
                    v |= u64::from(c & 0x7F) << shift;
                    if c & 0x80 == 0 {
                        break;
                    }
                }
                v
            }
            fn text(&mut self) -> String {
                let n = self.num() as usize;
                String::from_utf8_lossy(self.take(n)).into_owned()
            }
        }
        for chunk in &self.chunks {
            let mut c = Cur(chunk);
            while !c.0.is_empty() {
                let rec = c.num();
                let mask = u8_at(c.take(1), 0);
                let mut times = [None; 4];
                for (i, t) in times.iter_mut().enumerate() {
                    if mask >> i & 1 == 1 {
                        *t = Some(le64(c.take(8), 0) as i64);
                    }
                }
                let attributes = (mask >> 4 & 1 == 1).then(|| le32(c.take(4), 0));
                let mut ms = [0u16; 4];
                if mask >> 5 & 1 == 1 {
                    for m in &mut ms {
                        *m = c.num() as u16;
                    }
                }
                let fn_times = (mask >> 6 & 1 == 1).then(|| {
                    let fmask = u8_at(c.take(1), 0);
                    let mut f = [None; 4];
                    for (i, t) in f.iter_mut().enumerate() {
                        if fmask >> i & 1 == 1 {
                            let z = c.num();
                            let d = (z >> 1) as i64 ^ -((z & 1) as i64);
                            *t = Some(si_ms(&times, &ms, i).wrapping_add(d));
                        }
                    }
                    f
                });
                let names = (0..c.num())
                    .map(|_| (c.num(), le16(c.take(2), 0), c.text()))
                    .collect();
                let streams = (0..c.num()).map(|_| (c.text(), c.num())).collect();
                f(
                    rec,
                    Node {
                        seq: 0,
                        is_dir: false,
                        names,
                        streams,
                        times,
                        ms,
                        fn_raw: fn_pack(fn_times),
                        created: 0,
                        skip: false,
                        attributes,
                    },
                )?;
            }
        }
        Ok(())
    }
}

/// Path of a directory via the parent chain (memoized, cycle-safe). `seq` is the sequence
/// number from the parent reference; if it does not match the record, the reference is stale
/// (record reused) and there is no path. `memo` holds path and depth; directories deeper than
/// [`MAX_DEPTH`] have no path.
fn dir_path(
    nodes: &HashMap<u64, Node>,
    memo: &mut HashMap<u64, Option<(String, usize)>>,
    rec: u64,
    seq: u16,
) -> Option<String> {
    let mut chain = Vec::new();
    let mut cur = (rec, seq);
    let mut seen = HashSet::new();
    let base = loop {
        let nd = nodes.get(&cur.0);
        // The sequence number is checked before the memo, otherwise the result would depend on
        // whether the directory has already been resolved. The root is fixed and not checked.
        if cur.0 != ROOT && nd.is_none_or(|n| n.seq != cur.1) {
            break None;
        }
        if let Some(p) = memo.get(&cur.0) {
            break p.clone();
        }
        let Some(nd) = nd else {
            break None;
        };
        if !nd.is_dir || nd.skip || !seen.insert(cur.0) {
            break None;
        }
        let Some((parent, pseq, name)) = nd.names.first() else {
            break None;
        };
        chain.push((cur.0, name.clone()));
        cur = (*parent, *pseq);
    };
    let mut path = base;
    for (rec, name) in chain.into_iter().rev() {
        path = path
            .filter(|(_, depth)| *depth < MAX_DEPTH)
            .map(|(p, depth)| (super::util::join(&p, &name), depth + 1));
        memo.insert(rec, path.clone());
    }
    path.map(|(p, _)| p)
}

/// Path of an allocated file (or directory with streams) whose folder cannot be resolved:
/// `[orphan]/inode-<record>/…` with the record number of the lost folder and the folders known
/// below it, or `[orphan]/inode-<record>` with its own number if it has no name.
fn orphan_path(rec: u64, nd: &Node, dirs: &HashMap<u64, Node>) -> String {
    let Some((parent, pseq, name)) = nd.names.first() else {
        return format!("{ORPHAN}/inode-{rec}");
    };
    let mut parts = vec![name.as_str()];
    let mut cur = (*parent, *pseq);
    let mut seen = HashSet::from([rec]);
    while parts.len() < MAX_DEPTH && seen.insert(cur.0) {
        let known = dirs
            .get(&cur.0)
            .filter(|d| d.seq == cur.1 && d.is_dir && !d.skip)
            .and_then(|d| d.names.first());
        let Some((parent, pseq, name)) = known else {
            break;
        };
        parts.push(name);
        cur = (*parent, *pseq);
    }
    let mut path = format!("{ORPHAN}/inode-{}", cur.0);
    for p in parts.iter().rev() {
        path = super::util::join(&path, p);
    }
    path
}

/// Original path of a directory for deleted files. Allocated directories go through
/// [`dir_path`]; free directory records (`dead`) count if their sequence number matches the
/// reference – it is incremented by one when the record is freed. If the chain cannot be
/// resolved, the path starts with [`ORPHAN`]. `memo` holds path and depth of free
/// directories.
fn deleted_dir_path(
    nodes: &HashMap<u64, Node>,
    live_memo: &mut HashMap<u64, Option<(String, usize)>>,
    dead: &HashMap<u64, (Node, Vec<DelStream>)>,
    memo: &mut HashMap<u64, (String, usize)>,
    rec: u64,
    seq: u16,
) -> String {
    let orphan = || (ORPHAN.to_string(), 1usize);
    let mut chain = Vec::new();
    let mut cur = (rec, seq);
    let mut seen = HashSet::new();
    let base = loop {
        if cur.0 == ROOT || nodes.contains_key(&cur.0) {
            break match dir_path(nodes, live_memo, cur.0, cur.1) {
                Some(p) => {
                    let depth = p.split('/').filter(|s| !s.is_empty()).count();
                    (p, depth)
                }
                None => orphan(),
            };
        }
        let Some((nd, _)) = dead.get(&cur.0) else {
            break orphan();
        };
        let freed = if cur.1 == u16::MAX { 1 } else { cur.1 + 1 };
        if !nd.is_dir || nd.skip || (nd.seq != cur.1 && nd.seq != freed) {
            break orphan();
        }
        if let Some(p) = memo.get(&cur.0) {
            break p.clone();
        }
        let Some((parent, pseq, name)) = nd.names.first() else {
            break orphan();
        };
        if chain.len() >= MAX_DEPTH || !seen.insert(cur.0) {
            break orphan();
        }
        chain.push((cur.0, name.clone()));
        cur = (*parent, *pseq);
    };
    let mut path = base;
    for (rec, name) in chain.into_iter().rev() {
        path = if path.1 < MAX_DEPTH {
            (super::util::join(&path.0, &name), path.1 + 1)
        } else {
            (super::util::join(ORPHAN, &name), 2)
        };
        memo.insert(rec, path.clone());
    }
    path.0
}

/// LZNT1 decompression of one compression unit.
fn lznt1(input: &[u8], out_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(out_len);
    let mut p = 0;
    while p + 2 <= input.len() && out.len() < out_len {
        let h = le16(input, p);
        if h == 0 {
            break;
        }
        let csize = (h & 0x0FFF) as usize + 1;
        let data = sub(input, p + 2, csize.min(input.len().saturating_sub(p + 2)));
        p += 2 + csize;
        let start = out.len();
        if start % 4096 != 0 {
            out.resize(start.div_ceil(4096) * 4096, 0);
        }
        let start = out.len();
        if h & 0x8000 == 0 {
            out.extend_from_slice(&data[..data.len().min(4096)]);
            continue;
        }
        let mut i = 0;
        'chunk: while i < data.len() {
            let flags = data[i];
            i += 1;
            for bit in 0..8 {
                if i >= data.len() || out.len() - start >= 4096 {
                    break 'chunk;
                }
                if flags & (1 << bit) == 0 {
                    out.push(data[i]);
                    i += 1;
                    continue;
                }
                if i + 1 >= data.len() {
                    break 'chunk;
                }
                let t = le16(data, i) as usize;
                i += 2;
                let pos = out.len() - start;
                if pos == 0 {
                    return Err(ImageError::corrupt(
                        FMT,
                        "LZNT1 back reference at chunk start",
                    ));
                }
                let mut lmask = 0x0FFFusize;
                let mut dshift = 12;
                let mut k = pos - 1;
                while k >= 0x10 {
                    k >>= 1;
                    lmask >>= 1;
                    dshift -= 1;
                }
                let len = (t & lmask) + 3;
                let off = (t >> dshift) + 1;
                if off > pos {
                    return Err(ImageError::corrupt(
                        FMT,
                        "LZNT1 back reference out of range",
                    ));
                }
                // At most up to the end of the 4 KiB chunk; non-overlapping copies in one go.
                let n = len.min(4096 - (out.len() - start));
                let from = out.len() - off;
                if off >= n {
                    out.extend_from_within(from..from + n);
                } else {
                    for i in 0..n {
                        let c = out[from + i];
                        out.push(c);
                    }
                }
            }
        }
    }
    out.resize(out_len, 0);
    Ok(out)
}

/// Reader for compressed $DATA attributes (units of 2^n clusters).
struct Compressed {
    dev: Arc<dyn BlockDevice>,
    runs: Vec<ClusterRun>,
    cluster: u64,
    unit_clusters: u64,
    size: u64,
    init: u64,
    pos: u64,
    cache: Option<(u64, Vec<u8>)>,
}

impl Compressed {
    fn lcn(&self, vcn: u64) -> Option<Option<u64>> {
        let i = self.runs.partition_point(|r| r.0 <= vcn);
        let (v, len, lcn) = *self.runs.get(i.checked_sub(1)?)?;
        if vcn >= v + len {
            return None;
        }
        Some(lcn.and_then(|l| l.checked_add(vcn - v)))
    }

    fn load(&mut self, unit: u64) -> io::Result<()> {
        if self.cache.as_ref().is_some_and(|c| c.0 == unit) {
            return Ok(());
        }
        let ub = (self.unit_clusters * self.cluster) as usize;
        let first = unit * self.unit_clusters;
        let lcns: Vec<Option<u64>> = (first..first + self.unit_clusters)
            .map(|v| self.lcn(v).flatten())
            .collect();
        let allocated = lcns.iter().filter(|l| l.is_some()).count();
        // Read consecutive clusters in one go (usually the whole unit in one piece) instead of
        // one device access per cluster.
        let cl = self.cluster as usize;
        let mut raw = vec![0u8; allocated * cl];
        let present: Vec<u64> = lcns.iter().flatten().copied().collect();
        let mut i = 0;
        while i < present.len() {
            let mut n = 1;
            while i + n < present.len() && present[i + n - 1].checked_add(1) == Some(present[i + n])
            {
                n += 1;
            }
            let off = present[i]
                .checked_mul(self.cluster)
                .ok_or_else(|| io::Error::other("LCN overflow"))?;
            self.dev
                .read_exact_at(off, &mut raw[i * cl..(i + n) * cl])?;
            i += n;
        }
        let data = if allocated == 0 {
            vec![0u8; ub]
        } else if allocated as u64 == self.unit_clusters {
            raw
        } else {
            lznt1(&raw, ub).map_err(io::Error::other)?
        };
        self.cache = Some((unit, data));
        Ok(())
    }
}

impl Read for Compressed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let ub = self.unit_clusters * self.cluster;
        let mut n = (buf.len() as u64)
            .min(self.size - self.pos)
            .min(ub - self.pos % ub) as usize;
        if self.pos >= self.init {
            buf[..n].fill(0);
        } else {
            // not beyond the initialized length: zeros follow it, not the (old) data of the
            // compression unit
            n = (n as u64).min(self.init - self.pos) as usize;
            self.load(self.pos / ub)?;
            let rel = (self.pos % ub) as usize;
            let data = self
                .cache
                .as_ref()
                .map(|c| &c.1[rel..rel + n])
                .unwrap_or(&[]);
            buf[..n].copy_from_slice(data);
        }
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Compressed {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = seek_pos(self.pos, self.size, pos)?;
        Ok(self.pos)
    }
}

impl FileSystem for Ntfs {
    fn kind(&self) -> &'static str {
        "ntfs"
    }

    fn volume_info(&self) -> super::VolumeInfo {
        // Label: attribute $VOLUME_NAME (0x60, UTF-16) in MFT record 3 ($Volume).
        // Serial number: boot sector 0x48, 64 bits; Windows shows the low 32 bits as XXXX-XXXX.
        let label = self.record(3).ok().and_then(|rec| {
            parse_attrs(&rec)
                .into_iter()
                .find(|a| a.ty == 0x60)
                .and_then(|a| a.resident)
                .map(|v| utf16le(&v))
                .filter(|s| !s.trim().is_empty())
        });
        let mut boot = [0u8; 512];
        let serial = self.dev.read_exact_at(0, &mut boot).ok().and_then(|_| {
            let full = u64::from_le_bytes(boot[0x48..0x50].try_into().ok()?);
            (full != 0).then(|| {
                let low = full as u32;
                format!("{:04X}-{:04X}", low >> 16, low & 0xFFFF)
            })
        });
        super::VolumeInfo {
            label,
            serial,
            uuid: None,
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    fn open(&self, path: &str) -> Result<Box<dyn ReadSeek + '_>> {
        self.open_loc(self.index.get(path)?)
    }

    fn data_offset(&self, path: &str) -> Option<u64> {
        self.index.get(path).ok()?.data_offset()
    }

    fn unallocated(&self) -> Option<FreeSpace> {
        self.free.clone()
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.list()
    }

    fn allocated(&self, path: &str) -> Option<u64> {
        self.allocated_loc(self.index.get(path).ok()?)
    }
}

impl Loc {
    /// Byte offset of the first cluster (only deleted files with recoverable content).
    pub(crate) fn data_offset(&self) -> Option<u64> {
        self.del?.offset
    }
}

impl Ntfs {
    /// Opens the file for a locator of this file system.
    pub(crate) fn open_loc(&self, loc: &Loc) -> Result<Box<dyn ReadSeek + '_>> {
        if loc.slack {
            let r = self.record(loc.rec)?;
            return Ok(Box::new(Cursor::new(record_slack(&r).to_vec())));
        }
        match loc.del {
            // Clusters reallocated or run list incomplete: name and times only.
            Some(DelStream { ok: false, .. }) => Ok(Box::new(Cursor::new(Vec::new()))),
            del => self.open_stream(loc.rec, &loc.stream, del.is_some()),
        }
    }

    /// Allocated bytes of the file for a locator of this file system.
    pub(crate) fn allocated_loc(&self, loc: &Loc) -> Option<u64> {
        // The slack lies in the MFT record itself, so it has no clusters of its own.
        if loc.slack {
            return None;
        }
        if matches!(loc.del, Some(DelStream { ok: false, .. })) {
            return Some(0);
        }
        let r = self.record(loc.rec).ok()?;
        let ext: Vec<Attr> = self
            .with_list(loc.rec, parse_attrs(&r), loc.del.is_some())
            .ok()?
            .into_iter()
            .collect();
        // WOF: allocated is what the compressed stream occupies.
        let stream = if loc.stream.is_empty() && wof_algorithm(&ext).is_some() {
            wof::STREAM
        } else {
            loc.stream.as_str()
        };
        let ext: Vec<Attr> = ext
            .into_iter()
            .filter(|a| a.ty == AT_DATA && a.name == stream)
            .collect();
        if let Some(v) = ext.iter().find_map(|a| a.resident.as_ref()) {
            return Some(v.len() as u64);
        }
        let runs = self.cluster_runs(&ext).ok()?;
        Some(
            runs.iter()
                .filter(|(_, _, lcn)| lcn.is_some())
                .fold(0u64, |s, (_, len, _)| {
                    s.saturating_add(len.saturating_mul(self.cluster))
                }),
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dir(seq: u16, parent: u64, pseq: u16, name: &str) -> Node {
        Node {
            seq,
            is_dir: true,
            names: vec![(parent, pseq, name.to_string())],
            streams: Vec::new(),
            times: [None; 4],
            ms: [0; 4],
            fn_raw: [FN_NONE; 4],
            created: 0,
            skip: false,
            attributes: None,
        }
    }

    #[test]
    fn times_keep_milliseconds_and_file_name_times() {
        // 2020-09-13T12:26:40.1234567Z as FILETIME.
        let ft = (1_600_000_000u64 + 11_644_473_600) * 10_000_000 + 1_234_567;
        assert_eq!(filetime(ft), Some(1_600_000_000));
        assert_eq!(filetime_ms_part(ft), 124);
        assert_eq!(filetime_ms(ft), Some(1_600_000_000_123));
        assert_eq!(filetime_ms(0), None);
        let mut nd = dir(1, ROOT, 1, "a");
        nd.times = [Some(10), Some(20), Some(30), Some(40)];
        nd.ms = [0, 124, 0, 1];
        nd.fn_set(Some([Some(1_000), None, Some(3_000), Some(4_000)]));
        let mut e = Entry::new("a", 1);
        set_times(&mut e, &nd);
        assert_eq!(
            (e.btime, e.mtime, e.ctime, e.atime),
            (Some(10), Some(20), Some(30), Some(40))
        );
        assert_eq!(e.time_ms(crate::T_M), Some(20_123));
        assert_eq!(e.time_ms(crate::T_A), Some(40_000));
        assert_eq!(e.time_ms(crate::T_B), None);
        assert_eq!(
            [0, 1, 2, 3].map(|i| e.fn_time(i)),
            [None, Some(3_000), Some(4_000), Some(1_000)]
        );
        // The packed form keeps both.
        let mut p = Packed::default();
        p.push(7, &nd);
        let mut seen = None;
        p.for_each(|rec, n| {
            seen = Some((rec, n.ms, n.fn_get()));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, Some((7, nd.ms, nd.fn_get())));
    }

    #[test]
    fn slack_text_skips_names() {
        let utf16 = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        };
        // Free text in UTF-16 (remnant of a resident data stream)
        let mut b = vec![0xFF, 0xFF, 0, 0];
        b.extend(utf16("Reminder: call back 4A7F21C0"));
        assert!(slack_text(&b));
        // File name preceded by a $FILE_NAME header (length, namespace)
        let name = "Package_973_for_KB4489899.cat";
        let mut b = vec![0, 0, name.len() as u8, 1];
        b.extend(utf16(name));
        assert!(!slack_text(&b));
        // without a header, but shaped like a file name
        let mut b = vec![0xAA, 0xBB];
        b.extend(utf16("pressed (zipped) Folder.ZFSendToTarget"));
        assert!(!slack_text(&b));
        // EA name in ASCII
        let mut b = vec![0, 0, 22, 0, 0, 0];
        b.extend_from_slice(b"$KERNEL.PURGE.ESBCACHE");
        b.push(0);
        assert!(!slack_text(&b));
        // ASCII with line breaks
        assert!(slack_text(b"\0\0-----BEGIN PRIVATE KEY-----\nMIIEvQ\0"));
        assert!(!slack_text(b"\0\0Lantern4Harborxyz\0"));
    }

    fn memo() -> HashMap<u64, Option<(String, usize)>> {
        HashMap::from([(ROOT, Some((String::new(), 0)))])
    }

    /// A stale parent reference (wrong sequence number) never yields a path – not even if the
    /// directory was previously resolved via a valid reference.
    #[test]
    fn stale_parent_reference_is_independent_of_memo() {
        let nodes = HashMap::from([(100, dir(5, ROOT, 5, "foo"))]);
        let mut m = memo();
        assert_eq!(dir_path(&nodes, &mut m, 100, 3), None);
        assert_eq!(dir_path(&nodes, &mut m, 100, 5).as_deref(), Some("foo"));
        assert_eq!(dir_path(&nodes, &mut m, 100, 3), None);
    }

    /// The depth limit applies regardless of the order of resolution (ascending chains used to
    /// grow without limit via the memo), and directories that are too deep do not drag their
    /// ancestors down with them.
    #[test]
    fn depth_limit_is_consistent() {
        let n = MAX_DEPTH as u64 + 50;
        let mut nodes = HashMap::new();
        nodes.insert(1000, dir(1, ROOT, 5, "d"));
        for i in 1..n {
            nodes.insert(1000 + i, dir(1, 1000 + i - 1, 1, "d"));
        }
        let depth = |p: Option<String>| p.map(|p| p.split('/').count());
        // top to bottom (memo hit in every step)
        let mut m = memo();
        for i in 0..n {
            let got = depth(dir_path(&nodes, &mut m, 1000 + i, 1));
            let want = (i < MAX_DEPTH as u64).then_some(i as usize + 1);
            assert_eq!(got, want, "depth {i}");
        }
        // the deepest first, then an ancestor within the limit
        let mut m = memo();
        assert_eq!(dir_path(&nodes, &mut m, 1000 + n - 1, 1), None);
        assert_eq!(depth(dir_path(&nodes, &mut m, 1010, 1)), Some(11));
        // cycle
        let cyc = HashMap::from([(7, dir(1, 8, 1, "a")), (8, dir(1, 7, 1, "b"))]);
        assert_eq!(dir_path(&cyc, &mut memo(), 7, 1), None);
    }

    /// Allocated files whose folder record is destroyed stay listed, siblings together.
    #[test]
    fn live_file_without_folder_is_an_orphan() {
        let mut file = dir(1, 100, 1, "a.txt");
        file.is_dir = false;
        file.streams = vec![(String::new(), 5)];
        let mut reserved = dir(1, 100, 1, "x");
        reserved.names.clear();
        reserved.streams = vec![(":s".into(), 0)];
        // Folder 100 is known, its parent 90 is not.
        let dirs = HashMap::from([(100, dir(1, 90, 1, "sub"))]);
        let damage = super::super::util::Damage::default();
        let list = |rec, nd: &Node, dirs: &HashMap<u64, Node>| {
            let mut got = Vec::new();
            live_entries(rec, nd, dirs, &mut memo(), &damage, &mut |e, _| {
                got.push(e.path);
                Ok(())
            })
            .unwrap();
            got
        };
        assert_eq!(list(50, &file, &dirs), ["[orphan]/inode-90/sub/a.txt"]);
        let none = HashMap::new();
        assert_eq!(list(50, &file, &none), ["[orphan]/inode-100/a.txt"]);
        assert_eq!(damage.list().len(), 1, "{:?}", damage.list());
        assert!(damage.list()[0].starts_with("2× "));
        // Nameless reserved records are normal; a resolvable folder is unchanged.
        assert!(list(13, &reserved, &none).is_empty());
        let ok = HashMap::from([(100, dir(1, ROOT, 5, "sub"))]);
        assert_eq!(list(50, &file, &ok), ["sub/a.txt"]);
        // Streams of the root directory.
        let mut root = dir(5, ROOT, 5, ".");
        root.streams = vec![("note".into(), 3)];
        assert_eq!(list(ROOT, &root, &none), [":note"]);
        assert!(damage.list()[0].starts_with("2× "));
    }

    #[test]
    fn runlist_decoding() {
        // 0x18 clusters from LCN 0x5634, then 0x10 sparse, then 8 clusters at LCN delta -0x10
        let b = [0x21, 0x18, 0x34, 0x56, 0x01, 0x10, 0x11, 0x08, 0xF0, 0x00];
        let mut out = Vec::new();
        decode_runs(&b, 0, &mut out).unwrap();
        assert_eq!(
            out,
            vec![
                (0, 0x18, Some(0x5634)),
                (0x18, 0x10, None),
                (0x28, 8, Some(0x5624))
            ]
        );
    }

    #[test]
    fn lznt1_literal_and_backref() {
        // "abcabcabc": literals a,b,c, then back reference length 6 distance 3
        // flag byte 0b1000 (4th token is a back reference); at pos=3: lmask 0xFFF, dshift 12
        let t: u16 = ((3 - 1) << 12) | (6 - 3);
        let mut chunk = vec![0x08, b'a', b'b', b'c'];
        chunk.extend_from_slice(&t.to_le_bytes());
        let h: u16 = 0xB000 | (chunk.len() as u16 - 1);
        let mut input = h.to_le_bytes().to_vec();
        input.extend_from_slice(&chunk);
        let out = lznt1(&input, 9).unwrap();
        assert_eq!(&out, b"abcabcabc");
    }
}
