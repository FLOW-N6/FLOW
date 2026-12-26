//! The log of a VHDX ([MS-VHDX] 2.3): changes to the BAT and the metadata that a program wrote to
//! the log but may not have written to their place yet when the file was not closed cleanly.
//! [`replay`] applies the active sequence to an overlay in memory; the image file is only read.
//!
//! The log is a ring of entries (multiples of 4 KiB): a header with CRC-32C over the whole entry,
//! descriptors (`zero` ranges, `desc` data sectors) and the data sectors. The active sequence is
//! the valid run of entries with consecutive sequence numbers that ends with the highest one and
//! contains the entry its last header names as tail.
//!
//! Nothing is applied in part: a sequence that is broken, a newer entry outside of it, an image
//! shorter than the log says, or a log beyond the limits is an error with the reason. Only an
//! entry torn while being written directly after the sequence is left out, as the specification
//! provides (its changes were never written to their place).

use crate::BlockDevice;
use crate::container::util::{Backing, le32, le64, pread, pread_vec};
use crate::damage::DamageKind;
use crate::fs::ext4::crc32c;
use std::collections::BTreeMap;
use std::io;

const SECTOR: usize = 4096;
/// Header of an entry; descriptors have half of it.
const HEADER: usize = 64;
const DESCRIPTOR: usize = 32;
const MIB: u64 = 1 << 20;
/// Largest log that is replayed. Hyper-V and QEMU write 1 MiB; the size is a field of the image.
const MAX_LOG: u64 = 64 * MIB;
/// At most this many bytes, as a multiple of the log, are checked with CRC-32C: every 4 KiB of a
/// crafted log could start an entry as long as the whole log.
const MAX_CHECKED: u64 = 4;

/// Where the log lies and the GUID its entries must carry (from the current header).
#[derive(Debug, Clone, Copy)]
pub(super) struct Location {
    pub guid: [u8; 16],
    pub version: u16,
    pub offset: u64,
    pub len: u64,
}

/// What [`replay`] applied, for the note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Applied {
    pub entries: usize,
    /// An entry torn while being written follows the sequence and was left out.
    pub torn: bool,
}

/// A valid entry (checksum, GUID, descriptors and data sectors checked).
#[derive(Debug, Clone, Copy)]
struct Entry {
    len: usize,
    seq: u64,
    tail: usize,
    flushed: u64,
    last: u64,
}

struct Log<'a> {
    data: &'a [u8],
    guid: [u8; 16],
}

impl Log<'_> {
    /// Bytes `at..at + n` of the entry that starts at `start`, around the end of the ring; `at`
    /// and `n` never cross a sector.
    fn slice(&self, start: usize, at: usize, n: usize) -> &[u8] {
        let p = (start + at) % self.data.len();
        &self.data[p..p + n]
    }

    /// Header of an entry of this log: length and sequence number, not checked further.
    fn header(&self, start: usize) -> Option<(usize, u64)> {
        let h = self.slice(start, 0, HEADER);
        let len = le32(h, 8)? as usize;
        let seq = le64(h, 16)?;
        (h.starts_with(b"loge")
            && h[32..48] == self.guid
            && seq > 0
            && len >= SECTOR
            && len.is_multiple_of(SECTOR)
            && len <= self.data.len())
        .then_some((len, seq))
    }

    fn checksum_ok(&self, start: usize, len: usize) -> bool {
        let mut crc = !0u32;
        for s in (0..len).step_by(SECTOR) {
            let sector = self.slice(start, s, SECTOR);
            if s == 0 {
                crc = crc32c(crc, &sector[..4]);
                crc = crc32c(crc, &[0; 4]);
                crc = crc32c(crc, &sector[8..]);
            } else {
                crc = crc32c(crc, sector);
            }
        }
        le32(self.slice(start, 0, HEADER), 4) == Some(!crc)
    }

    fn descriptor(&self, start: usize, i: usize) -> &[u8] {
        self.slice(start, HEADER + i * DESCRIPTOR, DESCRIPTOR)
    }

    /// Number of descriptors and of the sectors they take up with the header.
    fn descriptors(&self, start: usize) -> Option<(usize, usize)> {
        let n = le32(self.slice(start, 0, HEADER), 24)? as usize;
        // Bounded by the length of the entry in `entry`.
        Some((n, (HEADER + n.checked_mul(DESCRIPTOR)?).div_ceil(SECTOR)))
    }

    /// The entry at `start`, if it is valid. `budget`: bytes still allowed for checksums.
    fn entry(&self, start: usize, budget: &mut u64) -> Result<Option<Entry>, String> {
        let Some((len, seq)) = self.header(start) else {
            return Ok(None);
        };
        *budget = budget
            .checked_sub(len as u64)
            .ok_or("too many overlapping entries")?;
        let h = self.slice(start, 0, HEADER);
        let (Some((count, desc_sectors)), Some(tail), Some(flushed), Some(last)) = (
            self.descriptors(start),
            le32(h, 12),
            le64(h, 48),
            le64(h, 56),
        ) else {
            return Ok(None);
        };
        let tail = tail as usize;
        if desc_sectors > len / SECTOR
            || !tail.is_multiple_of(SECTOR)
            || tail >= self.data.len()
            || !self.checksum_ok(start, len)
        {
            return Ok(None);
        }
        let mut sector = desc_sectors;
        for i in 0..count {
            let d = self.descriptor(start, i);
            let at = le64(d, 16).unwrap_or(1);
            if le64(d, 24) != Some(seq) || !at.is_multiple_of(SECTOR as u64) {
                return Ok(None);
            }
            if d.starts_with(b"zero") {
                if !le64(d, 8).is_some_and(|n| n.is_multiple_of(SECTOR as u64)) {
                    return Ok(None);
                }
            } else if d.starts_with(b"desc") {
                if sector >= len / SECTOR {
                    return Ok(None);
                }
                let s = self.slice(start, sector * SECTOR, SECTOR);
                // Torn sector: its two halves of the sequence number are from another write.
                if !s.starts_with(b"data")
                    || le32(s, 4) != Some((seq >> 32) as u32)
                    || le32(s, SECTOR - 4) != Some(seq as u32)
                {
                    return Ok(None);
                }
                sector += 1;
            } else {
                return Ok(None);
            }
        }
        // Every sector of the entry belongs to a descriptor.
        Ok((sector == len / SECTOR).then_some(Entry {
            len,
            seq,
            tail,
            flushed,
            last,
        }))
    }
}

/// What the overlay holds from a start offset on.
enum Patch {
    Zero,
    Data(Box<[u8; SECTOR]>),
}

/// The image file with the log applied; reads the file only.
pub(super) struct Overlay {
    file: Backing,
    size: u64,
    /// Start → (end, content), not overlapping.
    patches: BTreeMap<u64, (u64, Patch)>,
}

impl Overlay {
    /// `start..end` gets `patch`; later entries win.
    fn put(&mut self, start: u64, end: u64, patch: Patch) {
        // A range that begins before `start` keeps its front and, if it reaches further, its end.
        // Only zero ranges can be longer than one sector, so data is never split.
        if let Some((_, (e, _))) = self.patches.range_mut(..start).next_back()
            && *e > start
        {
            let old = std::mem::replace(e, start);
            if old > end {
                self.patches.insert(end, (old, Patch::Zero));
            }
        }
        while let Some((&s, (e, _))) = self.patches.range(start..end).next() {
            let e = *e;
            self.patches.remove(&s);
            if e > end {
                self.patches.insert(end, (e, Patch::Zero));
            }
        }
        self.patches.insert(start, (end, patch));
    }
}

impl BlockDevice for Overlay {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.size - offset);
        // One piece per call: a patch or the part of the file up to the next one.
        if let Some((s, (e, p))) = self.patches.range(..=offset).next_back()
            && *e > offset
        {
            let n = want.min(e - offset) as usize;
            match p {
                Patch::Zero => buf[..n].fill(0),
                Patch::Data(d) => {
                    let from = (offset - s) as usize;
                    buf[..n].copy_from_slice(&d[from..from + n]);
                }
            }
            return Ok(n);
        }
        let next = self
            .patches
            .range(offset..)
            .next()
            .map_or(u64::MAX, |(s, _)| *s);
        let n = want.min(next - offset) as usize;
        let got = pread(&self.file, offset, &mut buf[..n])?;
        if offset + got as u64 >= self.file.size() {
            // The log extends the file up to `size`; the new part reads as zeros.
            buf[got..n].fill(0);
            return Ok(n);
        }
        Ok(got)
    }

    fn warnings(&self) -> Vec<String> {
        self.file.warnings()
    }

    fn damaged_ranges(&self) -> Vec<(u64, u64)> {
        self.file.damaged_ranges()
    }

    fn damage_in(&self, offset: u64, len: u64, out: &mut dyn FnMut(u64, u64, DamageKind)) {
        self.file.damage_in(offset, len, out)
    }
}

/// Applies the log at `at` to an overlay over `file`. `Err`: the reason why it is not applied;
/// then nothing is.
pub(super) fn replay(file: &Backing, at: Location) -> Result<(Overlay, Applied), String> {
    if at.version != 0 {
        return Err(format!("log version {} unknown", at.version));
    }
    if at.len == 0
        || !at.len.is_multiple_of(MIB)
        || at.offset < MIB
        || !at.offset.is_multiple_of(MIB)
    {
        return Err("position of the log implausible".into());
    }
    if at.len > MAX_LOG {
        return Err(format!("log larger than {} MiB", MAX_LOG / MIB));
    }
    let data = pread_vec(file, at.offset, at.len, MAX_LOG).map_err(|e| e.to_string())?;
    let log = Log {
        data: &data,
        guid: at.guid,
    };
    let sectors = data.len() / SECTOR;
    let mut budget = at.len * MAX_CHECKED;
    // Each start is checked once, however many sequences run over it.
    let mut entries: Vec<Option<Entry>> = Vec::with_capacity(sectors);
    for i in 0..sectors {
        entries.push(log.entry(i * SECTOR, &mut budget)?);
    }
    let get = |at: usize| entries.get(at / SECTOR).copied().flatten();

    // The newest entry ends the active sequence; backwards from there is not possible (the length
    // is in the header in front), so follow the entries from the tail it names.
    let (head_at, head) = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| Some((i * SECTOR, (*e)?)))
        .max_by_key(|(_, e)| e.seq)
        .ok_or("no valid entry in the log")?;
    let mut run: Vec<usize> = Vec::new();
    let (mut pos, mut used) = (head.tail, 0usize);
    let mut prev: Option<u64> = None;
    loop {
        let e = get(pos)
            .filter(|e| prev.is_none_or(|p| p.checked_add(1) == Some(e.seq)))
            .ok_or("the entries of the log are not complete")?;
        used += e.len;
        if used > data.len() {
            return Err("the entries of the log overlap".into());
        }
        run.push(pos);
        if pos == head_at {
            break;
        }
        prev = Some(e.seq);
        pos = (pos + e.len) % data.len();
    }
    if head.flushed > file.size() {
        return Err(format!(
            "the image file is shorter ({} bytes) than when the log was written ({})",
            file.size(),
            head.flushed
        ));
    }
    let torn = used < data.len()
        && log
            .header((head_at + head.len) % data.len())
            .is_some_and(|(_, seq)| Some(seq) == head.seq.checked_add(1));

    let mut out = Overlay {
        file: file.clone(),
        size: file.size().max(head.last),
        patches: BTreeMap::new(),
    };
    for &start in &run {
        let (count, mut sector) = log.descriptors(start).unwrap_or_default();
        for i in 0..count {
            let d = log.descriptor(start, i);
            let from = le64(d, 16).unwrap_or(0);
            let zero = d.starts_with(b"zero");
            let len = if zero {
                le64(d, 8).unwrap_or(0)
            } else {
                SECTOR as u64
            };
            let end = from
                .checked_add(len)
                .filter(|e| *e <= out.size)
                .ok_or("a change in the log lies beyond the end of the image")?;
            if zero {
                if len > 0 {
                    out.put(from, end, Patch::Zero);
                }
                continue;
            }
            // The first 8 and the last 4 bytes of the sector are in the descriptor: their place
            // in the data sector is taken by signature and sequence number.
            let mut s = Box::new([0u8; SECTOR]);
            s.copy_from_slice(log.slice(start, sector * SECTOR, SECTOR));
            s[..8].copy_from_slice(&d[8..16]);
            s[SECTOR - 4..].copy_from_slice(&d[4..8]);
            sector += 1;
            out.put(from, end, Patch::Data(s));
        }
    }
    Ok((
        out,
        Applied {
            entries: run.len(),
            torn,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemDevice;
    use std::sync::Arc;

    const GUID: [u8; 16] = [7; 16];
    const LOG_AT: usize = 1 << 20;
    const LOG_LEN: usize = 1 << 20;
    /// Image: 1 MiB head, 1 MiB log, 1 MiB data of 0xEE.
    const SIZE: usize = 3 << 20;
    const DATA_AT: u64 = 2 << 20;

    enum Op {
        Zero(u64, u64),
        Data(u64, u8),
    }

    fn entry(seq: u64, tail: usize, ops: &[Op]) -> Vec<u8> {
        let desc = (HEADER + ops.len() * DESCRIPTOR).div_ceil(SECTOR) * SECTOR;
        let mut e = vec![0u8; desc];
        e[..4].copy_from_slice(b"loge");
        e[12..16].copy_from_slice(&(tail as u32).to_le_bytes());
        e[16..24].copy_from_slice(&seq.to_le_bytes());
        e[24..28].copy_from_slice(&(ops.len() as u32).to_le_bytes());
        e[32..48].copy_from_slice(&GUID);
        e[48..56].copy_from_slice(&(SIZE as u64).to_le_bytes());
        e[56..64].copy_from_slice(&(SIZE as u64).to_le_bytes());
        for (i, op) in ops.iter().enumerate() {
            let d = HEADER + i * DESCRIPTOR;
            e[d + 24..d + 32].copy_from_slice(&seq.to_le_bytes());
            match op {
                Op::Zero(at, len) => {
                    e[d..d + 4].copy_from_slice(b"zero");
                    e[d + 8..d + 16].copy_from_slice(&len.to_le_bytes());
                    e[d + 16..d + 24].copy_from_slice(&at.to_le_bytes());
                }
                Op::Data(at, byte) => {
                    e[d..d + 4].copy_from_slice(b"desc");
                    e[d + 4..d + 16].fill(*byte);
                    e[d + 16..d + 24].copy_from_slice(&at.to_le_bytes());
                    let mut s = vec![*byte; SECTOR];
                    s[..4].copy_from_slice(b"data");
                    s[4..8].copy_from_slice(&((seq >> 32) as u32).to_le_bytes());
                    s[SECTOR - 4..].copy_from_slice(&(seq as u32).to_le_bytes());
                    e.extend(s);
                }
            }
        }
        let len = e.len() as u32;
        e[8..12].copy_from_slice(&len.to_le_bytes());
        seal(&mut e);
        e
    }

    fn seal(e: &mut [u8]) {
        e[4..8].fill(0);
        let crc = !crc32c(!0, e);
        e[4..8].copy_from_slice(&crc.to_le_bytes());
    }

    fn image(entries: &[(usize, &[u8])]) -> Vec<u8> {
        let mut img = vec![0u8; SIZE];
        img[DATA_AT as usize..].fill(0xEE);
        for (at, e) in entries {
            for (i, b) in e.iter().enumerate() {
                img[LOG_AT + (at + i) % LOG_LEN] = *b;
            }
        }
        img
    }

    fn at() -> Location {
        Location {
            guid: GUID,
            version: 0,
            offset: LOG_AT as u64,
            len: LOG_LEN as u64,
        }
    }

    fn run(img: Vec<u8>) -> Result<(Overlay, Applied), String> {
        replay(&(Arc::new(MemDevice(img)) as Backing), at())
    }

    /// The byte the 4-KiB sector `i` of the data area is filled with.
    fn sector(o: &Overlay, i: u64) -> u8 {
        let mut b = vec![1u8; SECTOR];
        o.read_exact_at(DATA_AT + i * SECTOR as u64, &mut b)
            .expect("read");
        assert!(b.iter().all(|x| *x == b[0]), "sector {i} not uniform");
        b[0]
    }

    const S: u64 = SECTOR as u64;

    #[test]
    fn valid_log_is_applied_in_order() {
        let a = entry(10, 0, &[Op::Data(DATA_AT, 1), Op::Zero(DATA_AT + S, 4 * S)]);
        let b = entry(11, 0, &[Op::Data(DATA_AT + 2 * S, 2), Op::Zero(DATA_AT, S)]);
        // Descriptors over two sectors.
        let many: Vec<Op> = (0..130)
            .map(|i| Op::Data(DATA_AT + (8 + i) * S, 3))
            .collect();
        let c = entry(12, 0, &many);
        let img = image(&[(0, &a), (a.len(), &b), (a.len() + b.len(), &c)]);
        let raw = img.clone();
        let (o, applied) = run(img).expect("valid");
        assert_eq!(
            applied,
            Applied {
                entries: 3,
                torn: false
            }
        );
        let got: Vec<u8> = (0..9).map(|i| sector(&o, i)).collect();
        assert_eq!(got, [0, 0, 2, 0, 0, 0xEE, 0xEE, 0xEE, 3]);
        assert_eq!((sector(&o, 137), sector(&o, 138)), (3, 0xEE));
        // Reads across the borders of patches equal the image with the changes written.
        let mut want = raw;
        let base = DATA_AT as usize;
        want[base..base + 5 * SECTOR].fill(0);
        want[base + 2 * SECTOR..base + 3 * SECTOR].fill(2);
        want[base + 8 * SECTOR..base + 138 * SECTOR].fill(3);
        let mut all = vec![0u8; SIZE];
        o.read_exact_at(0, &mut all).expect("read");
        assert!(all == want);
        let mut part = vec![0u8; 3 * SECTOR];
        o.read_exact_at(DATA_AT + 5000, &mut part).expect("read");
        assert!(part == want[base + 5000..base + 5000 + 3 * SECTOR]);
    }

    /// The sequence starts at the tail the newest entry names; older entries of the ring are not
    /// applied again.
    #[test]
    fn only_the_active_sequence_counts() {
        let old = entry(9, 0, &[Op::Data(DATA_AT + S, 9)]);
        let new = entry(10, old.len(), &[Op::Data(DATA_AT, 1)]);
        let (o, applied) = run(image(&[(0, &old), (old.len(), &new)])).expect("valid");
        assert_eq!(applied.entries, 1);
        assert_eq!((sector(&o, 0), sector(&o, 1)), (1, 0xEE));
    }

    #[test]
    fn log_wraps_around_the_end_of_the_ring() {
        // Two sectors before the end: the second entry and its data continue at the start.
        let first = LOG_LEN - 3 * SECTOR;
        let a = entry(5, first, &[Op::Data(DATA_AT, 1)]);
        let b = entry(6, first, &[Op::Data(DATA_AT + S, 2), Op::Data(DATA_AT, 3)]);
        let c = entry(7, first, &[Op::Data(DATA_AT + 2 * S, 4)]);
        let second = first + a.len();
        let img = image(&[
            (first, &a),
            (second, &b),
            ((second + b.len()) % LOG_LEN, &c),
        ]);
        let (o, applied) = run(img).expect("valid");
        assert_eq!(applied.entries, 3);
        assert_eq!([sector(&o, 0), sector(&o, 1), sector(&o, 2)], [3, 2, 4]);
    }

    #[test]
    fn torn_entries() {
        let a = entry(10, 0, &[Op::Data(DATA_AT, 1)]);
        let b = entry(11, 0, &[Op::Data(DATA_AT + S, 2)]);
        let c = entry(12, 0, &[Op::Data(DATA_AT + 2 * S, 3)]);
        let (at_b, at_c) = (a.len(), a.len() + b.len());
        // The last one torn (its data sector still holds something else): left out and named.
        let mut torn = c.clone();
        torn[SECTOR..].fill(0x55);
        let (o, applied) = run(image(&[(0, &a), (at_b, &b), (at_c, &torn)])).expect("valid");
        assert_eq!(
            applied,
            Applied {
                entries: 2,
                torn: true
            }
        );
        assert_eq!([sector(&o, 1), sector(&o, 2)], [2, 0xEE]);
        // One in the middle: nothing is applied, not even the entry before it.
        let mut torn = b.clone();
        torn[SECTOR..].fill(0x55);
        let e = run(image(&[(0, &a), (at_b, &torn), (at_c, &c)])).err();
        assert_eq!(
            e.as_deref(),
            Some("the entries of the log are not complete")
        );
        // A half-written data sector is found by its sequence number even with a matching
        // checksum.
        let mut half = a.clone();
        let n = half.len();
        half[n - 4..].fill(0);
        seal(&mut half);
        let e = run(image(&[(0, &half)])).err();
        assert_eq!(e.as_deref(), Some("no valid entry in the log"));
    }

    #[test]
    fn wrong_guid_or_checksum_is_not_applied() {
        let good = entry(10, 0, &[Op::Data(DATA_AT, 1)]);
        assert!(run(image(&[(0, &good)])).is_ok());
        let mut guid = good.clone();
        guid[40] ^= 1;
        seal(&mut guid);
        let mut crc = good.clone();
        crc[100] ^= 1;
        for bad in [guid, crc] {
            let e = run(image(&[(0, &bad)])).err();
            assert_eq!(e.as_deref(), Some("no valid entry in the log"));
        }
    }

    #[test]
    fn implausible_logs_are_refused() {
        let reason = |img: Vec<u8>, at: Location| {
            replay(&(Arc::new(MemDevice(img)) as Backing), at)
                .err()
                .expect("refused")
        };
        let good = entry(10, 0, &[Op::Data(DATA_AT, 1)]);
        let img = image(&[(0, &good)]);
        for (loc, want) in [
            (Location { version: 1, ..at() }, "version"),
            (Location { len: 0, ..at() }, "position"),
            (
                Location {
                    offset: 4096,
                    ..at()
                },
                "position",
            ),
            (
                Location {
                    len: 4095 << 20,
                    ..at()
                },
                "larger than",
            ),
            (
                Location {
                    offset: 3 << 20,
                    ..at()
                },
                "too short",
            ),
        ] {
            let e = reason(img.clone(), loc);
            assert!(e.contains(want), "{e}");
        }
        // Image cut off since the log was written.
        let mut cut = entry(10, 0, &[Op::Data(DATA_AT, 1)]);
        cut[48..56].copy_from_slice(&(SIZE as u64 + 1).to_le_bytes());
        seal(&mut cut);
        assert!(reason(image(&[(0, &cut)]), at()).contains("shorter"));
        // Changes beyond the end, also with an overflowing length.
        for op in [Op::Data(SIZE as u64, 1), Op::Zero(S, u64::MAX - S + 1)] {
            let e = entry(10, 0, &[op]);
            assert!(reason(image(&[(0, &e)]), at()).contains("beyond the end"));
        }
        // More descriptors than the entry can hold.
        let mut count = good.clone();
        count[24..28].fill(0xff);
        seal(&mut count);
        assert!(reason(image(&[(0, &count)]), at()).contains("no valid entry"));
        // Every sector claims to start an entry as long as the log.
        let mut heads = image(&[]);
        for s in (0..LOG_LEN).step_by(SECTOR) {
            let h = &mut heads[LOG_AT + s..][..HEADER];
            h[..HEADER].copy_from_slice(&good[..HEADER]);
            h[8..12].copy_from_slice(&(LOG_LEN as u32).to_le_bytes());
        }
        assert!(reason(heads, at()).contains("overlapping"));
    }

    /// The log says that the file was being extended: the new part reads as zeros.
    #[test]
    fn file_extended_by_the_log() {
        let mut e = entry(10, 0, &[Op::Data(SIZE as u64 + S, 1)]);
        e[56..64].copy_from_slice(&(SIZE as u64 + 3 * S).to_le_bytes());
        seal(&mut e);
        let (o, _) = run(image(&[(0, &e)])).expect("valid");
        assert_eq!(o.size(), SIZE as u64 + 3 * S);
        let n = (SIZE as u64 - DATA_AT) / S;
        let got: Vec<u8> = (n - 1..n + 3).map(|i| sector(&o, i)).collect();
        assert_eq!(got, [0xEE, 0, 1, 0]);
    }
}
