//! ext4 fast-commit area (read-only), following the kernel documentation
//! (Documentation/filesystems/ext4/journal.rst, section "Fast commits").
//!
//! With the `fast_commit` feature, `fsync` writes a short sequence of tags into the last blocks
//! of the journal instead of a full jbd2 transaction. Each tag is `tag` (le16), `len` (le16)
//! and `len` bytes of value:
//!
//! | Tag | Value |
//! |---|---|
//! | `ADD_RANGE` (1) | inode, extent (12 bytes as in the extent tree) |
//! | `DEL_RANGE` (2) | inode, first logical block, count |
//! | `CREAT` (3), `LINK` (4), `UNLINK` (5) | parent inode, inode, name |
//! | `INODE` (6) | inode number, raw inode (128 bytes + `i_extra_isize`) |
//! | `PAD` (7) | padding up to the end of the block |
//! | `TAIL` (8) | transaction number, CRC32C; extends to the end of the block |
//! | `HEAD` (9) | features, transaction number |
//!
//! A fast commit starts at a block boundary and ends with `TAIL`; the CRC32C (initial value 0,
//! no final inversion) covers all bytes since the previous `TAIL` up to and including the
//! transaction number in the `TAIL`. `HEAD` only precedes the first fast commit of a transaction.
//!
//! The area is rewritten from the start after every full transaction, but never cleared: fast
//! commits of older transactions remain behind it. [`FastCommit::parse`] therefore tests every
//! block on its own as a possible start and only accepts sequences whose `TAIL` carries the
//! matching CRC (and the same transaction number as a `HEAD` of the sequence). A half-overwritten
//! older sequence is thus dropped. The sequences are ordered by transaction number and position;
//! "newer" below means: further back in this order.
//!
//! Inode numbers get reused: tags before the newest `CREAT` of a number belong to an earlier
//! file and are discarded, so that no old name points to newer content.
//!
//! What counts for deleted files: names (`CREAT`, `LINK`, `UNLINK` – a created name is also a
//! finding if its inode is free today), older inode copies (`INODE`) and the block mapping from
//! `ADD_RANGE`/`DEL_RANGE`. The latter is needed because a fast commit does not write extent
//! leaves outside the inode.

use super::super::util::{component, le16, le32, sub};
use std::collections::{BTreeMap, HashMap};

const TAG_ADD_RANGE: u16 = 1;
const TAG_DEL_RANGE: u16 = 2;
const TAG_CREAT: u16 = 3;
const TAG_LINK: u16 = 4;
const TAG_UNLINK: u16 = 5;
const TAG_INODE: u16 = 6;
const TAG_PAD: u16 = 7;
const TAG_TAIL: u16 = 8;
const TAG_HEAD: u16 = 9;

/// At most this many tags are kept.
const MAX_TAGS: usize = 4_000_000;

/// Name from `CREAT`, `LINK` or `UNLINK`.
pub(super) struct Name {
    pub parent: u32,
    pub ino: u32,
    pub name: String,
    /// `CREAT`: the inode number was newly assigned here.
    creat: bool,
}

/// Inode copy from an `INODE` tag.
pub(super) struct OldInode {
    /// Transaction in which the fast commit ran.
    pub tid: u32,
    /// Position in the order of all tags.
    ord: u32,
    /// Padded with zeros to the file system's inode size.
    pub raw: Vec<u8>,
}

/// Contiguous range of a file according to `ADD_RANGE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Extent {
    pub lblk: u64,
    pub len: u64,
    pub pblk: u64,
    /// Preallocated but not written: reads as zeros.
    pub unwritten: bool,
}

struct RangeOp {
    ord: u32,
    lblk: u64,
    len: u64,
    /// `None`: `DEL_RANGE`.
    pblk: Option<u64>,
    unwritten: bool,
}

enum Tag {
    Name(Name),
    Inode(u32, Vec<u8>),
    Range(u32, RangeOp),
}

#[derive(Default)]
pub(super) struct FastCommit {
    /// In tag order (oldest first).
    pub names: Vec<Name>,
    /// Per inode the copies, newest first.
    inodes: HashMap<u32, Vec<OldInode>>,
    /// Per inode the range changes, oldest first.
    ranges: HashMap<u32, Vec<RangeOp>>,
}

impl FastCommit {
    /// Reads the `count` blocks of the area via `read` (block size `bs`). `max_ino` and
    /// `inode_size` come from the file system's superblock.
    pub(super) fn parse(
        count: u64,
        bs: usize,
        max_ino: u32,
        inode_size: usize,
        mut read: impl FnMut(u64) -> Option<Vec<u8>>,
    ) -> FastCommit {
        // Valid sequences: (transaction, first block, tags).
        let mut segs: Vec<(u32, u64, Vec<Tag>)> = Vec::new();
        let mut pending: Vec<Tag> = Vec::new();
        let mut crc = 0u32;
        let mut head: Option<u32> = None;
        // First block of the current sequence; `None` between two sequences.
        let mut seg_start: Option<u64> = None;
        let mut kept = 0usize;
        'blocks: for i in 0..count {
            let reset = |pending: &mut Vec<Tag>,
                         crc: &mut u32,
                         head: &mut Option<u32>,
                         start: &mut Option<u64>| {
                pending.clear();
                *crc = 0;
                *head = None;
                *start = None;
            };
            let Some(blk) = read(i).filter(|b| b.len() == bs) else {
                reset(&mut pending, &mut crc, &mut head, &mut seg_start);
                continue;
            };
            // Second attempt: if the CRC of a sequence that began in an earlier block fails,
            // this block itself may be a valid start (what precedes it is then the remnant of
            // an overwritten older sequence).
            'attempt: loop {
                let first = *seg_start.get_or_insert(i);
                let mut p = 0usize;
                while p + 4 <= bs {
                    let tag = le16(&blk, p);
                    let len = le16(&blk, p + 2) as usize;
                    let val = sub(&blk, p + 4, len);
                    if val.len() != len {
                        reset(&mut pending, &mut crc, &mut head, &mut seg_start);
                        continue 'blocks;
                    }
                    if tag == TAG_TAIL {
                        let tid = le32(val, 0);
                        if len >= 8
                            && p + 4 + len == bs
                            && crc32c(crc, sub(&blk, p, 8)) == le32(val, 4)
                            && head.is_none_or(|h| h == tid)
                            && kept + pending.len() <= MAX_TAGS
                        {
                            kept += pending.len();
                            segs.push((tid, first, std::mem::take(&mut pending)));
                        } else if first != i {
                            reset(&mut pending, &mut crc, &mut head, &mut seg_start);
                            continue 'attempt;
                        }
                        reset(&mut pending, &mut crc, &mut head, &mut seg_start);
                        continue 'blocks;
                    }
                    let parsed = match tag {
                        TAG_ADD_RANGE if len == 16 => {
                            let raw_len = u64::from(le16(val, 8));
                            let (n, unwritten) = if raw_len > 32768 {
                                (raw_len - 32768, true)
                            } else {
                                (raw_len, false)
                            };
                            Some(Some(Tag::Range(
                                le32(val, 0),
                                RangeOp {
                                    ord: 0,
                                    lblk: u64::from(le32(val, 4)),
                                    len: n,
                                    pblk: Some(
                                        u64::from(le16(val, 10)) << 32 | u64::from(le32(val, 12)),
                                    ),
                                    unwritten,
                                },
                            )))
                        }
                        TAG_DEL_RANGE if len == 12 => Some(Some(Tag::Range(
                            le32(val, 0),
                            RangeOp {
                                ord: 0,
                                lblk: u64::from(le32(val, 4)),
                                len: u64::from(le32(val, 8)),
                                pblk: None,
                                unwritten: false,
                            },
                        ))),
                        TAG_CREAT | TAG_LINK | TAG_UNLINK if (9..=8 + 255).contains(&len) => {
                            // An unusable name discards only this tag, not the sequence.
                            Some(
                                std::str::from_utf8(sub(val, 8, len - 8))
                                    .ok()
                                    .filter(|n| !n.chars().any(char::is_control))
                                    .and_then(|n| component(n.to_string()))
                                    .map(|name| {
                                        Tag::Name(Name {
                                            parent: le32(val, 0),
                                            ino: le32(val, 4),
                                            name,
                                            creat: tag == TAG_CREAT,
                                        })
                                    }),
                            )
                        }
                        TAG_INODE if len >= 4 + 128 => {
                            let mut raw = sub(val, 4, (len - 4).min(inode_size)).to_vec();
                            raw.resize(inode_size, 0);
                            Some(Some(Tag::Inode(le32(val, 0), raw)))
                        }
                        TAG_PAD => Some(None),
                        TAG_HEAD if len == 8 && le32(val, 0) == 0 => {
                            head = Some(le32(val, 4));
                            Some(None)
                        }
                        _ => None,
                    };
                    let Some(parsed) = parsed else {
                        // No retry as a sequence start (unlike a CRC failure): tag parsing
                        // depends only on this block's bytes, so it would fail at the same tag.
                        reset(&mut pending, &mut crc, &mut head, &mut seg_start);
                        continue 'blocks;
                    };
                    crc = crc32c(crc, sub(&blk, p, 4 + len));
                    if let Some(t) = parsed {
                        let ino_ok = |n: u32| n != 0 && n <= max_ino;
                        let ok = match &t {
                            Tag::Name(n) => ino_ok(n.parent) && ino_ok(n.ino),
                            Tag::Inode(n, _) | Tag::Range(n, _) => ino_ok(*n),
                        };
                        if ok && pending.len() < MAX_TAGS {
                            pending.push(t);
                        }
                    }
                    p += 4 + len;
                }
                break;
            }
        }
        segs.sort_by_key(|s| (s.0, s.1));
        // Newest CREAT per inode number: (sequence, tag position). Everything older belongs to
        // an earlier file with the same number. The driver writes inode and ranges of a new
        // file in the same fast commit before its CREAT, so the sequence counts there.
        let mut born: HashMap<u32, (usize, u32)> = HashMap::new();
        let mut ord = 0u32;
        for (k, (_, _, tags)) in segs.iter().enumerate() {
            for t in tags {
                ord += 1;
                if let Tag::Name(n) = t
                    && n.creat
                {
                    born.insert(n.ino, (k, ord));
                }
            }
        }
        let mut fc = FastCommit::default();
        let mut ord = 0u32;
        for (k, (tid, _, tags)) in segs.into_iter().enumerate() {
            for t in tags {
                ord += 1;
                let ino = match &t {
                    Tag::Name(n) => n.ino,
                    Tag::Inode(n, _) | Tag::Range(n, _) => *n,
                };
                let (born_seg, born_ord) = born.get(&ino).copied().unwrap_or((0, 0));
                match t {
                    Tag::Name(n) if ord >= born_ord => fc.names.push(n),
                    Tag::Inode(ino, raw) if k >= born_seg => {
                        fc.inodes
                            .entry(ino)
                            .or_default()
                            .push(OldInode { tid, ord, raw });
                    }
                    Tag::Range(ino, mut op) if k >= born_seg => {
                        op.ord = ord;
                        fc.ranges.entry(ino).or_default().push(op);
                    }
                    _ => {}
                }
            }
        }
        for list in fc.inodes.values_mut() {
            list.reverse();
        }
        fc
    }

    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty() && self.inodes.is_empty()
    }

    /// Copies of inode `ino`, newest first.
    pub(super) fn inodes(&self, ino: u32) -> &[OldInode] {
        self.inodes.get(&ino).map_or(&[], Vec::as_slice)
    }

    /// All inode numbers with at least one copy, ascending.
    pub(super) fn inode_numbers(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.inodes.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// Block mapping of inode `ino` from all `ADD_RANGE`/`DEL_RANGE` up to copy `upto`,
    /// ascending and non-overlapping. The caller checks whether it is complete.
    pub(super) fn extents(&self, ino: u32, upto: &OldInode) -> Vec<Extent> {
        // By first block; ranges in it never overlap.
        let mut map: BTreeMap<u64, Extent> = BTreeMap::new();
        for op in self.ranges.get(&ino).map_or(&[][..], Vec::as_slice) {
            if op.ord > upto.ord {
                break;
            }
            let Some(end) = op.lblk.checked_add(op.len).filter(|_| op.len > 0) else {
                continue;
            };
            // Remove covered parts of existing ranges.
            while let Some((&at, &e)) = map.range(..end).next_back() {
                let e_end = e.lblk + e.len;
                if e_end <= op.lblk {
                    break;
                }
                map.remove(&at);
                if e_end > end {
                    let rest = Extent {
                        lblk: end,
                        len: e_end - end,
                        pblk: e.pblk.saturating_add(end - e.lblk),
                        unwritten: e.unwritten,
                    };
                    map.insert(end, rest);
                }
                if e.lblk < op.lblk {
                    let len = op.lblk - e.lblk;
                    map.insert(at, Extent { len, ..e });
                    break;
                }
            }
            if let Some(pblk) = op.pblk {
                let new = Extent {
                    lblk: op.lblk,
                    len: op.len,
                    pblk,
                    unwritten: op.unwritten,
                };
                map.insert(op.lblk, new);
            }
        }
        map.into_values().collect()
    }
}

/// CRC32C (Castagnoli) as the driver computes it: initial value `crc`, no inversion.
pub(crate) fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    c >> 1 ^ 0x82F6_3B78
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    for &b in data {
        crc = TABLE[usize::from(crc as u8 ^ b)] ^ crc >> 8;
    }
    crc
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn tlv(tag: u16, val: &[u8]) -> Vec<u8> {
        let mut v = tag.to_le_bytes().to_vec();
        v.extend((val.len() as u16).to_le_bytes());
        v.extend(val);
        v
    }

    /// Terminates `body` with a TAIL up to the end of the block.
    fn block(body: &[u8], tid: u32, bs: usize) -> Vec<u8> {
        let mut b = body.to_vec();
        b.extend(TAG_TAIL.to_le_bytes());
        b.extend(((bs - body.len() - 4) as u16).to_le_bytes());
        b.extend(tid.to_le_bytes());
        let crc = crc32c(0, &b);
        b.extend(crc.to_le_bytes());
        b.resize(bs, 0);
        b
    }

    fn name(tag: u16, parent: u32, ino: u32, n: &str) -> Vec<u8> {
        let mut v = parent.to_le_bytes().to_vec();
        v.extend(ino.to_le_bytes());
        v.extend(n.as_bytes());
        tlv(tag, &v)
    }

    #[test]
    fn crc32c_check_value() {
        // Check value of CRC-32C with initial value and final inversion ~0.
        assert_eq!(!crc32c(!0, b"123456789"), 0xE306_9283);
    }

    #[test]
    fn only_sequences_with_valid_tail_count() {
        let bs = 1024;
        let good = block(&name(TAG_UNLINK, 2, 12, "a.txt"), 7, bs);
        let mut bad_crc = block(&name(TAG_UNLINK, 2, 13, "b.txt"), 7, bs);
        bad_crc[12] ^= 1;
        let mut head = tlv(TAG_HEAD, &[0, 0, 0, 0, 9, 0, 0, 0]);
        head.extend(name(TAG_CREAT, 2, 14, "c.txt"));
        let wrong_tid = block(&head, 8, bs);
        let stale = block(&name(TAG_LINK, 2, 15, "old.txt"), 3, bs);
        let blocks = [vec![0u8; bs], good, bad_crc, wrong_tid, stale];
        let fc = FastCommit::parse(5, bs, 100, 256, |i| blocks.get(i as usize).cloned());
        let names: Vec<&str> = fc.names.iter().map(|n| n.name.as_str()).collect();
        // Older transaction first.
        assert_eq!(names, ["old.txt", "a.txt"]);
    }

    #[test]
    fn reused_inode_number_drops_older_tags() {
        let bs = 1024;
        let inode = |ino: u32, mark: u8| {
            let mut v = ino.to_le_bytes().to_vec();
            v.extend([mark; 160]);
            tlv(TAG_INODE, &v)
        };
        let mut a = inode(12, 1);
        a.extend(name(TAG_CREAT, 2, 12, "first.txt"));
        let mut b = name(TAG_UNLINK, 2, 12, "first.txt");
        b.extend(inode(12, 2));
        b.extend(name(TAG_CREAT, 2, 12, "second.txt"));
        let c = name(TAG_UNLINK, 2, 12, "second.txt");
        let blocks = [block(&a, 3, bs), block(&b, 4, bs), block(&c, 4, bs)];
        let fc = FastCommit::parse(3, bs, 100, 256, |i| blocks.get(i as usize).cloned());
        let names: Vec<&str> = fc.names.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["second.txt", "second.txt"]);
        let marks: Vec<u8> = fc.inodes(12).iter().map(|i| i.raw[0]).collect();
        assert_eq!(marks, [2]);
    }

    #[test]
    fn sequence_spans_blocks_with_pad() {
        let bs = 1024;
        let mut first = name(TAG_UNLINK, 2, 12, "a.txt");
        let pad = bs - first.len() - 4;
        first.extend(tlv(TAG_PAD, &vec![0u8; pad]));
        let mut second = name(TAG_UNLINK, 2, 13, "b.txt");
        second.extend(TAG_TAIL.to_le_bytes());
        second.extend(((bs - second.len() - 2) as u16).to_le_bytes());
        second.extend(5u32.to_le_bytes());
        let crc = crc32c(crc32c(0, &first), &second);
        second.extend(crc.to_le_bytes());
        second.resize(bs, 0);
        let blocks = [first, second.clone()];
        let fc = FastCommit::parse(2, bs, 100, 256, |i| blocks.get(i as usize).cloned());
        assert_eq!(fc.names.len(), 2);
        // Without the first block the CRC of the second does not match.
        let fc = FastCommit::parse(1, bs, 100, 256, |_| Some(second.clone()));
        assert!(fc.is_empty());
    }

    /// A valid sequence is preceded by the start of an older one without its end.
    #[test]
    fn valid_sequence_after_torn_one() {
        let bs = 1024;
        let mut torn = name(TAG_UNLINK, 2, 12, "torn.txt");
        let pad = bs - torn.len() - 4;
        torn.extend(tlv(TAG_PAD, &vec![0u8; pad]));
        let blocks = [torn, block(&name(TAG_UNLINK, 2, 13, "ok.txt"), 7, bs)];
        let fc = FastCommit::parse(2, bs, 100, 256, |i| blocks.get(i as usize).cloned());
        let names: Vec<&str> = fc.names.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["ok.txt"]);
    }

    #[test]
    fn ranges_replace_and_delete() {
        let add = |lblk: u32, len: u16, pblk: u32| {
            let mut v = 12u32.to_le_bytes().to_vec();
            v.extend(lblk.to_le_bytes());
            v.extend(len.to_le_bytes());
            v.extend(0u16.to_le_bytes());
            v.extend(pblk.to_le_bytes());
            tlv(TAG_ADD_RANGE, &v)
        };
        let mut body = add(0, 32768 + 10, 100);
        body.extend(add(0, 10, 100));
        body.extend(add(4, 2, 500));
        let mut del = 12u32.to_le_bytes().to_vec();
        del.extend(8u32.to_le_bytes());
        del.extend(100u32.to_le_bytes());
        body.extend(tlv(TAG_DEL_RANGE, &del));
        let mut ino = 12u32.to_le_bytes().to_vec();
        ino.extend([0u8; 160]);
        body.extend(tlv(TAG_INODE, &ino));
        body.extend(add(20, 1, 900)); // after the inode copy: does not count
        let blk = block(&body, 4, 1024);
        let fc = FastCommit::parse(1, 1024, 100, 256, |_| Some(blk.clone()));
        let old = &fc.inodes(12)[0];
        assert_eq!((old.tid, old.raw.len()), (4, 256));
        let e = |lblk, len, pblk| Extent {
            lblk,
            len,
            pblk,
            unwritten: false,
        };
        assert_eq!(
            fc.extents(12, old),
            [e(0, 4, 100), e(4, 2, 500), e(6, 2, 106)]
        );
    }

    /// Many separate ranges: the time must not grow with their square.
    #[test]
    fn many_ranges_stay_fast() {
        let n = 200_000u64;
        let ranges = (0..n)
            .map(|i| RangeOp {
                ord: 0,
                lblk: (n - i) * 2,
                len: 1,
                pblk: Some(i),
                unwritten: false,
            })
            .collect();
        let fc = FastCommit {
            ranges: HashMap::from([(12, ranges)]),
            ..FastCommit::default()
        };
        let upto = OldInode {
            tid: 0,
            ord: 1,
            raw: Vec::new(),
        };
        let start = std::time::Instant::now();
        let got = fc.extents(12, &upto);
        assert_eq!(got.len() as u64, n);
        assert!(got.is_sorted_by_key(|e| e.lblk));
        assert!(start.elapsed().as_secs() < 20);
    }
}
