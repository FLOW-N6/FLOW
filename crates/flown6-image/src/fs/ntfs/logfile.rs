//! Names of deleted files from `$LogFile` (state `logfile`, ADR 0028), following the public
//! description of the Log File Service (Linux kernel documentation and NTFS structures).
//!
//! Layout: two restart pages (`RSTR`) at the start, then `RCRD` pages with fixups. The
//! restart area gives the page size, usable length, the data offset within a page and the
//! number of sequence bits of an LSN; the lower bits of an LSN times 8 are the file offset
//! of its record. Every record starts with a 0x30-byte header (LSN, data length, type);
//! its data continues across page boundaries (from the data offset of the next page, at the
//! end of the file wrapping back to the first log page).
//!
//! Reading uses no transaction logic: every page with valid fixups is searched for records.
//! A record only counts if its LSN matches its position; for records spanning several pages
//! the following pages must be at least as recent as the record and the last one must report
//! the end of a record. The pages before the first log page (copies of the most recently
//! written pages) count with the file offset from their header; records that run past such
//! a copy are discarded.
//!
//! Only operations that carry the file and parent reference themselves are evaluated:
//!
//! - AddIndexEntryRoot/Allocation and DeleteIndexEntryRoot/Allocation (redo or undo
//!   data): a whole index entry with `$FILE_NAME`, checked as in the `$I30` slack.
//! - InitializeFileRecordSegment (redo data): a whole MFT entry; the entry number follows
//!   from the record's target (VCN and sector in `$MFT`) and must match the number in the
//!   entry.
//!
//! Per file the record with the highest LSN wins (the last name). The times are those of the
//! logged entry, i.e. the state at the time of the record. Not evaluated: attribute
//! operations (CreateAttribute, UpdateResidentValue …), which would first have to be mapped
//! to a file via the open attribute table.

use super::journals::{Cand, DirNames, Found, IndexEntry, Mft, clean_name};
use super::{Ntfs, REF_MASK, fixup_sig, node, parse_attrs};
use crate::fs::util::{RunReader, le16, le32, le64, sub};
use std::cell::Cell;

/// MFT entry of `$LogFile`.
const LOGFILE: u64 = 2;
/// Header of a Log File Service record.
const LFS_HDR: usize = 0x30;
/// Header of an NTFS log record (without the LCN list).
const LOG_REC_HDR: usize = 0x20;
/// Largest record data length that is reassembled.
const MAX_RECORD: usize = 1 << 20;
/// At most this many bytes of `$LogFile` are searched (64 MiB is typical).
const MAX_LOG_BYTES: u64 = 4 << 30;
const OP_INITIALIZE_FILE_RECORD_SEGMENT: u16 = 0x02;
const OP_ADD_INDEX_ENTRY_ROOT: u16 = 0x0C;
const OP_DELETE_INDEX_ENTRY_ALLOCATION: u16 = 0x0F;
/// Unix seconds at 2200-01-01.
const UNIX_MAX: i64 = 7_258_118_400;

/// Log geometry from the restart area.
struct Layout {
    page: usize,
    /// Usable length of the file.
    size: u64,
    /// Offset of the records within a page.
    data_off: usize,
    /// First page after the restart pages (start of the page copies).
    tail_start: u64,
    /// First log page; the log wraps back here at the end of the file.
    first_page: u64,
    major: u16,
    /// Mask of the LSN bits that carry the file offset (in units of 8 bytes).
    mask: u64,
}

/// Reads a restart page at `off`; returns the current LSN and the geometry.
fn restart(rd: &RunReader, off: u64) -> Option<(u64, Layout)> {
    let mut head = [0u8; 0x20];
    rd.read_exact_at(off, &mut head).ok()?;
    let sys = le32(&head, 0x10) as usize;
    let page = le32(&head, 0x14) as usize;
    let size_ok = |n: usize| (512..=65536).contains(&n) && n.is_power_of_two();
    if &head[0..4] != b"RSTR" || !size_ok(sys) || !size_ok(page) {
        return None;
    }
    let mut buf = vec![0u8; sys];
    rd.read_exact_at(off, &mut buf).ok()?;
    let b = fixup_sig(buf, b"RSTR").ok()?;
    let major = le16(&b, 0x1C);
    let ra = le16(&b, 0x18) as usize;
    if !(1..=2).contains(&major) || !ra.is_multiple_of(8) || ra + 0x30 > sys {
        return None;
    }
    let current_lsn = le64(&b, ra);
    let seq_bits = le32(&b, ra + 0x10);
    let size = le64(&b, ra + 0x18);
    let rec_hdr_len = le16(&b, ra + 0x24) as usize;
    let data_off = le16(&b, ra + 0x26) as usize;
    let tail_start = 2 * sys as u64;
    let first_page = if major >= 2 {
        0x22 * page as u64
    } else {
        tail_start + 2 * page as u64
    };
    // The sequence bits follow from the file length: 67 − bit length.
    let bit_len = 64 - size.leading_zeros();
    if size > rd.size()
        || size < first_page + page as u64
        || seq_bits != 67u32.saturating_sub(bit_len)
        || !(4..=60).contains(&seq_bits)
        || rec_hdr_len != LFS_HDR
        || !data_off.is_multiple_of(8)
        || data_off < 0x28 + 2 * (page / 512 + 1)
        || data_off + LFS_HDR >= page
    {
        return None;
    }
    Some((
        current_lsn,
        Layout {
            page,
            size,
            data_off,
            tail_start,
            first_page,
            major,
            mask: (1u64 << (64 - seq_bits)) - 1,
        },
    ))
}

/// Searches `$LogFile`; directory names go to `names`.
pub(super) fn scan(fs: &Ntfs, mft: &Mft, names: &mut DirNames) -> Vec<Cand> {
    let mut found = Found::default();
    let Some(rd) = reader(fs) else {
        return Vec::new();
    };
    // Two restart pages; the second lies one system page after the first.
    let a = restart(&rd, 0);
    let second = a.as_ref().map_or(4096, |(_, l)| l.tail_start / 2);
    let b = restart(&rd, second);
    let lay = match (a, b) {
        (Some(a), Some(b)) => {
            if b.0 > a.0 {
                b.1
            } else {
                a.1
            }
        }
        (Some(x), None) | (None, Some(x)) => x.1,
        (None, None) => return Vec::new(),
    };
    let page_at = |off: u64| -> Option<Vec<u8>> {
        let mut b = vec![0u8; lay.page];
        rd.read_exact_at(off, &mut b).ok()?;
        fixup_sig(b, b"RCRD").ok()
    };
    let end = lay.size.min(MAX_LOG_BYTES);
    // Following pages for records across page boundaries: at most four per page on average,
    // so that a crafted log cannot multiply the reading.
    let budget = Cell::new(end / lay.page as u64 * 4);
    let next_page = |off: u64| -> Option<Vec<u8>> {
        budget.set(budget.get().checked_sub(1)?);
        page_at(off)
    };
    let mut off = lay.tail_start;
    while off + lay.page as u64 <= end {
        if let Some(p) = page_at(off) {
            scan_page(&lay, &p, off, &next_page, &mut |data, lsn| {
                record(fs, data, lsn, mft, names, &mut found);
            });
        }
        off += lay.page as u64;
    }
    found.into_cands()
}

fn reader(fs: &Ntfs) -> Option<RunReader> {
    let rec = fs.record(LOGFILE).ok()?;
    if le16(&rec, 0x16) & 1 == 0 {
        return None;
    }
    let attrs = fs.with_list(LOGFILE, parse_attrs(&rec), false).ok()?;
    fs.data_reader_plain(&attrs, "").ok()
}

/// Finds the records of a page (after fixup) and passes the data of each client record with
/// its LSN to `sink`.
fn scan_page(
    lay: &Layout,
    p: &[u8],
    off: u64,
    page_at: &dyn Fn(u64) -> Option<Vec<u8>>,
    sink: &mut dyn FnMut(&[u8], u64),
) {
    let page = lay.page as u64;
    let tail = off < lay.first_page;
    // Page copies give their actual file offset in the header (from version 2.0 at 0x3C,
    // before that in the LSN field).
    let virt = if !tail {
        off
    } else {
        let v = if lay.major >= 2 {
            u64::from(le32(p, 0x3C))
        } else {
            le64(p, 8)
        };
        if v % page != 0 || v < lay.first_page || v >= lay.size {
            return;
        }
        v
    };
    let page_lsn = le64(p, 8);
    let mut q = lay.data_off;
    while q + LFS_HDR <= lay.page {
        let lsn = le64(p, q);
        let len = le32(p, q + 0x18) as usize;
        let kind = le32(p, q + 0x20);
        let valid = lsn != 0
            && (lsn & lay.mask).checked_mul(8) == Some(virt + q as u64)
            && matches!(kind, 1 | 2)
            && le16(p, q + 0x28) <= 1
            && len <= MAX_RECORD
            && ((tail && lay.major < 2) || lsn <= page_lsn);
        if !valid {
            q += 8;
            continue;
        }
        let start = q + LFS_HDR;
        if len <= lay.page - start {
            if kind == 1 {
                sink(&p[start..start + len], lsn);
            }
            q = (start + len).next_multiple_of(8);
            continue;
        }
        if !tail
            && kind == 1
            && let Some(data) = multi_page(lay, &p[start..], off, lsn, len, page_at)
        {
            sink(&data, lsn);
        }
        return;
    }
}

/// Reassembles the data of a record that starts on the page at `off` and continues over
/// following pages.
fn multi_page(
    lay: &Layout,
    first: &[u8],
    off: u64,
    lsn: u64,
    len: usize,
    page_at: &dyn Fn(u64) -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(len);
    data.extend_from_slice(first);
    let mut next = off;
    while data.len() < len {
        next += lay.page as u64;
        if next + lay.page as u64 > lay.size {
            next = lay.first_page;
        }
        if next == off {
            return None;
        }
        let np = page_at(next)?;
        // An older page belongs to an earlier cycle of the log.
        if le64(&np, 8) < lsn {
            return None;
        }
        let take = (len - data.len()).min(lay.page - lay.data_off);
        data.extend_from_slice(&np[lay.data_off..lay.data_off + take]);
        // The last page must report the end of a record that is not older.
        if data.len() == len && (le32(&np, 0x10) & 1 == 0 || le64(&np, 0x20) < lsn) {
            return None;
        }
    }
    Some(data)
}

/// Evaluates an NTFS log record (header: redo/undo operation, offsets and lengths relative
/// to the record start, target VCN).
fn record(fs: &Ntfs, data: &[u8], lsn: u64, mft: &Mft, names: &mut DirNames, found: &mut Found) {
    if data.len() < LOG_REC_HDR {
        return;
    }
    let hdr_end = LOG_REC_HDR + le16(data, 0x0E) as usize * 8;
    for (i, at) in [(0usize, 4usize), (1, 8)] {
        let op = le16(data, i * 2);
        let off = le16(data, at) as usize;
        let len = le16(data, at + 2) as usize;
        let d = sub(data, off, len);
        if len == 0 || off < hdr_end || d.len() != len {
            continue;
        }
        let entry = match op {
            OP_ADD_INDEX_ENTRY_ROOT..=OP_DELETE_INDEX_ENTRY_ALLOCATION => {
                super::journals::index_entry(d, mft)
            }
            // Only as redo: the undo side carries no entry.
            OP_INITIALIZE_FILE_RECORD_SEGMENT if i == 0 => file_record(fs, data, d, mft),
            _ => None,
        };
        if let Some(e) = entry {
            found.add(e, lsn, mft, names);
        }
    }
}

/// Redo data of InitializeFileRecordSegment: a whole MFT entry as it is in memory
/// (without fixups).
fn file_record(fs: &Ntfs, hdr: &[u8], d: &[u8], mft: &Mft) -> Option<IndexEntry> {
    if d.get(0..4) != Some(b"FILE") || d.len() < 0x38 || d.len() as u64 > fs.record_size {
        return None;
    }
    // Target of the record: VCN in $MFT plus offset in sectors; the entry starts at 0.
    if le16(hdr, 0x10) != 0 {
        return None;
    }
    let pos = le64(hdr, 0x18)
        .checked_mul(fs.cluster)?
        .checked_add(u64::from(le16(hdr, 0x14)) * 512)?;
    if pos % fs.record_size != 0 {
        return None;
    }
    let rno = pos / fs.record_size;
    // Since NTFS 3.1 the entry number is stored in the entry (fixup field from 0x30).
    if le16(d, 4) >= 0x30 && u64::from(le32(d, 0x2C)) != rno & 0xFFFF_FFFF {
        return None;
    }
    // In-use base entry.
    if le16(d, 0x16) & 1 == 0 || le64(d, 0x20) & REF_MASK != 0 {
        return None;
    }
    let mut rec = d.to_vec();
    rec.resize(fs.record_size as usize, 0);
    let nd = node(&rec, &parse_attrs(&rec));
    let (parent, pseq, name) = nd.names.first()?.clone();
    let file = (rno, nd.seq);
    let units: Vec<u16> = name.encode_utf16().collect();
    let name = clean_name(&units)?;
    if nd.skip
        || name.contains(char::REPLACEMENT_CHARACTER)
        || !mft.plausible(file)
        || parent == rno
        || parent >= mft.total
        || pseq == 0
        || nd
            .times
            .iter()
            .any(|t| !t.is_some_and(|t| (0..UNIX_MAX).contains(&t)))
    {
        return None;
    }
    Some(IndexEntry {
        cand: Cand {
            file,
            parent: (parent, pseq),
            name,
            times: nd.times,
        },
        is_dir: nd.is_dir,
        dos: false,
        len: d.len(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const PAGE: usize = 4096;

    fn layout(major: u16, pages: u64) -> Layout {
        let size = pages * PAGE as u64;
        let first_page = if major >= 2 { 0x22 } else { 4 } * PAGE as u64;
        Layout {
            page: PAGE,
            size,
            data_off: 0x40,
            tail_start: 2 * PAGE as u64,
            first_page,
            major,
            mask: (1u64 << (64 - (67 - (64 - size.leading_zeros())))) - 1,
        }
    }

    /// In-memory log: pages by file offset, without fixups (already applied).
    struct Log {
        lay: Layout,
        pages: RefCell<HashMap<u64, Vec<u8>>>,
    }

    impl Log {
        fn page(&self, off: u64) -> std::cell::RefMut<'_, Vec<u8>> {
            std::cell::RefMut::map(self.pages.borrow_mut(), |m| {
                m.entry(off).or_insert_with(|| {
                    let mut p = vec![0u8; PAGE];
                    p[0..4].copy_from_slice(b"RCRD");
                    p
                })
            })
        }

        /// Writes a record with sequence `seq` at file offset `off`.
        fn put(&self, seq: u64, off: u64, data: &[u8]) -> u64 {
            let lsn = (seq << self.lay.mask.count_ones()) | (off / 8);
            let mut hdr = vec![0u8; LFS_HDR];
            hdr[0..8].copy_from_slice(&lsn.to_le_bytes());
            hdr[0x18..0x1C].copy_from_slice(&(data.len() as u32).to_le_bytes());
            hdr[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
            let (mut po, mut q) = (
                off / PAGE as u64 * PAGE as u64,
                (off % PAGE as u64) as usize,
            );
            self.page(po)[q..q + LFS_HDR].copy_from_slice(&hdr);
            q += LFS_HDR;
            let mut rest = data;
            loop {
                let n = rest.len().min(PAGE - q);
                let mut p = self.page(po);
                p[q..q + n].copy_from_slice(&rest[..n]);
                let last = le64(&p, 8).max(lsn);
                p[8..16].copy_from_slice(&last.to_le_bytes());
                rest = &rest[n..];
                if rest.is_empty() {
                    p[0x10] = 1;
                    p[0x20..0x28].copy_from_slice(&lsn.to_le_bytes());
                    return lsn;
                }
                drop(p);
                po += PAGE as u64;
                if po >= self.lay.size {
                    po = self.lay.first_page;
                }
                q = self.lay.data_off;
            }
        }

        fn scan(&self) -> Vec<(u64, Vec<u8>)> {
            let pages = self.pages.borrow();
            let page_at = |off: u64| pages.get(&off).cloned();
            let mut out = Vec::new();
            let mut offs: Vec<&u64> = pages.keys().collect();
            offs.sort();
            for &off in offs {
                scan_page(&self.lay, &pages[&off], off, &page_at, &mut |d, lsn| {
                    out.push((lsn, d.to_vec()));
                });
            }
            out.sort();
            out
        }
    }

    fn log(major: u16, pages: u64) -> Log {
        Log {
            lay: layout(major, pages),
            pages: RefCell::new(HashMap::new()),
        }
    }

    #[test]
    fn records_in_and_across_pages() {
        let l = log(1, 64);
        let fp = l.lay.first_page;
        let a = vec![0x11u8; 100];
        let b = vec![0x22u8; 9000]; // across two page boundaries
        let c = vec![0x33u8; 64];
        let la = l.put(7, fp + 0x40, &a);
        let lb = l.put(7, fp + 0x40 + 0x30 + 104, &b);
        // b ends on the third page; c follows directly after it.
        let used_first = PAGE - (0x40 + 0x30 + 104 + 0x30);
        let rest = b.len() - used_first - (PAGE - 0x40);
        let qc = (0x40 + rest).next_multiple_of(8) as u64;
        let lc = l.put(7, fp + 2 * PAGE as u64 + qc, &c);
        assert_eq!(
            l.scan(),
            vec![(la, a.clone()), (lb, b.clone()), (lc, c.clone())]
        );

        // Following page from an earlier cycle (smaller LSN): the record is discarded.
        l.page(fp + PAGE as u64)[8..16].copy_from_slice(&1u64.to_le_bytes());
        assert_eq!(l.scan(), vec![(la, a.clone()), (lc, c.clone())]);
    }

    #[test]
    fn wraps_to_first_page_and_checks_position() {
        let l = log(1, 8);
        let fp = l.lay.first_page;
        let last = l.lay.size - PAGE as u64;
        let d = vec![0x44u8; 6000];
        let lsn = l.put(3, last + 0x40, &d);
        assert_eq!(l.scan(), vec![(lsn, d.clone())]);
        assert!(l.pages.borrow().contains_key(&fp));
        // A record whose LSN does not match its position does not count.
        let l = log(1, 8);
        l.put(3, fp + 0x40, &[0x55; 40]);
        let moved = l.page(fp)[0x40..0x40 + 0x30 + 40].to_vec();
        l.page(fp)[0x40..0x40 + 0x30 + 40].fill(0);
        l.page(fp)[0x100..0x100 + 0x30 + 40].copy_from_slice(&moved);
        assert!(l.scan().is_empty());
    }

    #[test]
    fn tail_copies_use_offset_from_header() {
        for major in [1u16, 2] {
            let l = log(major, 64);
            let target = l.lay.first_page + 5 * PAGE as u64;
            let lsn = l.put(9, target + 0x48, &[0x66; 80]);
            // The page exists only as a copy in the area before the first log page.
            let mut p = l.pages.borrow_mut().remove(&target).unwrap();
            if major >= 2 {
                p[0x3C..0x40].copy_from_slice(&(target as u32).to_le_bytes());
            } else {
                p[8..16].copy_from_slice(&target.to_le_bytes());
            }
            l.pages.borrow_mut().insert(2 * PAGE as u64, p);
            assert_eq!(l.scan(), vec![(lsn, vec![0x66; 80])], "Version {major}");
        }
    }
}
