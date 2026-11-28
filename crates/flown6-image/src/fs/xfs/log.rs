//! Internal XFS log (read-only, without recovery): collects logged
//! inode states (core and extent list of the data fork) for deleted files.
//!
//! Layout following "XFS Algorithms & Data Structures", chapter "Journaling Log": log records
//! with a header (`0xFEEDBABE`, big endian) at 512-byte boundaries; the first word of every
//! data sector is replaced by the cycle number, the original is in the header
//! (`h_cycle_data`, for large records additionally in extension headers). Inside are
//! operations (header 12 bytes, big endian), which may be continued across records.
//! Log items (type and region count, 16 bits each) and `xfs_log_dinode` are in the
//! byte order of the writing computer (`h_fmt`); extents are in the on-disk format.

use super::{Ext, Xfs, parse_ext};
use crate::fs::util::{be16, be32, be64, le16, le32, le64, read_vec, sub};
use std::collections::HashMap;

const REC_MAGIC: u32 = 0xFEED_BABE;
const CYCLE_SIZE: usize = 32 * 1024;
const SECTOR: usize = 512;
/// Largest record length (XFS: 256 KiB).
const MAX_REC: usize = 256 * 1024;
/// At most this much log is read.
const MAX_LOG: u64 = 2 << 30;
/// Limit for the number of collected inode states.
const MAX_ITEMS: usize = 1 << 20;
/// Limit for buffered parts of continued operations (all together).
const MAX_PARTIAL: usize = 64 << 20;
const FMT_LINUX_BE: u32 = 2;
const FMT_IRIX_BE: u32 = 3;

const OP_CONTINUE: u8 = 0x4;
const OP_WAS_CONT: u8 = 0x8;
const LI_INODE: u16 = 0x123B;
const ILOG_DEXT: u32 = 0x4;
const INODE_MAGIC: u16 = 0x494E;

/// Last logged state of an inode.
#[derive(Debug, Default, Clone)]
pub(super) struct Logged {
    /// LSN and core (`xfs_log_dinode` converted to on-disk order: only the fields
    /// that are needed).
    pub core_lsn: u64,
    pub mode: u16,
    pub size: u64,
    pub flags2: u64,
    pub version: u8,
    pub times: [u64; 4],
    pub ext_lsn: u64,
    pub exts: Vec<Ext>,
}

/// Endian-dependent reader for log items.
#[derive(Clone, Copy)]
struct End(bool);

impl End {
    fn u16(self, b: &[u8], o: usize) -> u16 {
        if self.0 { be16(b, o) } else { le16(b, o) }
    }
    fn u32(self, b: &[u8], o: usize) -> u32 {
        if self.0 { be32(b, o) } else { le32(b, o) }
    }
    fn u64(self, b: &[u8], o: usize) -> u64 {
        if self.0 { be64(b, o) } else { le64(b, o) }
    }
}

/// State of a transaction while walking the operations.
#[derive(Default)]
struct Tid {
    /// Part of a continued operation.
    partial: Option<Vec<u8>>,
    /// Regions still expected for the current item, and its index.
    left: u16,
    region: u16,
    /// Current inode item: inode number, fields, size of the data fork region.
    inode: Option<(u64, u32, u16)>,
}

/// Reads the internal log and returns inode number → last state.
pub(super) fn scan(fs: &Xfs, sb: &[u8]) -> HashMap<u64, Logged> {
    let mut out = HashMap::new();
    let g = &fs.g;
    let logstart = be64(sb, 48);
    let logblocks = be32(sb, 96) as u64;
    if logstart == 0 || logblocks == 0 {
        return out; // external log
    }
    let Some(base) = g.extent_byte(logstart, logblocks) else {
        return out;
    };
    let len = logblocks.saturating_mul(g.bs).min(MAX_LOG);
    // 1. Find the record headers (window by window), order by LSN.
    let mut recs = Vec::new();
    let win = 1u64 << 20;
    let mut pos = 0u64;
    while pos < len {
        let n = win.min(len - pos);
        let Ok(buf) = read_vec(fs.dev.as_ref(), base + pos, n as usize, super::FMT) else {
            break;
        };
        for s in (0..buf.len()).step_by(SECTOR) {
            if be32(&buf, s) == REC_MAGIC && matches!(be32(&buf, s + 8), 1 | 2) {
                recs.push((be64(&buf, s + 16), pos + s as u64));
                if recs.len() >= MAX_ITEMS {
                    break;
                }
            }
        }
        pos += n;
    }
    recs.sort_unstable();
    let mut tids: HashMap<u32, Tid> = HashMap::new();
    let mut pbytes = 0usize;
    for (lsn, off) in recs {
        let Some(data) = record(fs, base, off, len) else {
            continue;
        };
        let (fmt, nops, body) = data;
        let end = End(matches!(fmt, FMT_LINUX_BE | FMT_IRIX_BE));
        ops(&body, nops, lsn, end, &mut tids, &mut pbytes, &mut out);
        if out.len() >= MAX_ITEMS || tids.len() >= MAX_ITEMS {
            break;
        }
    }
    out
}

/// Reads a record and restores the sector starts: (h_fmt, operations, data).
fn record(fs: &Xfs, base: u64, off: u64, loglen: u64) -> Option<(u32, u32, Vec<u8>)> {
    let h = read_vec(fs.dev.as_ref(), base + off, SECTOR, super::FMT).ok()?;
    let hlen = be32(&h, 12) as usize;
    let version = be32(&h, 8);
    let hsize = if version == 2 {
        be32(&h, 320) as usize
    } else {
        0
    };
    if hlen == 0 || hlen > MAX_REC || hsize > MAX_REC {
        return None;
    }
    let nhdr = if hsize > CYCLE_SIZE {
        hsize.div_ceil(CYCLE_SIZE)
    } else {
        1
    };
    let data_off = off + (nhdr * SECTOR) as u64;
    if data_off + hlen as u64 > loglen {
        return None; // record runs across the end of the log (wrap-around): not supported
    }
    let hdrs = read_vec(fs.dev.as_ref(), base + off, nhdr * SECTOR, super::FMT).ok()?;
    let mut body = read_vec(fs.dev.as_ref(), base + data_off, hlen, super::FMT).ok()?;
    for (i, sec) in body.chunks_mut(SECTOR).enumerate() {
        let (j, k) = (i / 64, i % 64);
        let at = if j == 0 {
            44 + 4 * k
        } else {
            j * SECTOR + 4 + 4 * k
        };
        if at + 4 > hdrs.len() || sec.len() < 4 {
            break;
        }
        sec[..4].copy_from_slice(&hdrs[at..at + 4]);
    }
    Some((be32(&h, 300), be32(&h, 40), body))
}

/// Walks the operations of a record.
fn ops(
    body: &[u8],
    nops: u32,
    lsn: u64,
    end: End,
    tids: &mut HashMap<u32, Tid>,
    pbytes: &mut usize,
    out: &mut HashMap<u64, Logged>,
) {
    let mut p = 0usize;
    for _ in 0..nops.min(1 << 20) {
        if p + 12 > body.len() {
            return;
        }
        let tid = be32(body, p);
        let len = be32(body, p + 4) as usize;
        let flags = body[p + 9];
        let Some(payload) = body.get(p + 12..p + 12 + len) else {
            return;
        };
        p += 12 + len;
        let t = tids.entry(tid).or_default();
        let full: Vec<u8>;
        let whole: &[u8] = if flags & OP_WAS_CONT != 0 {
            let mut buf = t.partial.take().unwrap_or_default();
            *pbytes = pbytes.saturating_sub(buf.len());
            if buf.len() + payload.len() > MAX_REC * 8 {
                *t = Tid::default();
                continue;
            }
            buf.extend_from_slice(payload);
            if flags & OP_CONTINUE != 0 {
                keep(t, buf, pbytes);
                continue;
            }
            full = buf;
            &full
        } else if flags & OP_CONTINUE != 0 {
            keep(t, payload.to_vec(), pbytes);
            continue;
        } else {
            payload
        };
        item(t, whole, lsn, end, out);
    }
}

/// Remembers the part of a continued operation (bounded in total).
fn keep(t: &mut Tid, buf: Vec<u8>, pbytes: &mut usize) {
    if *pbytes + buf.len() > MAX_PARTIAL {
        *t = Tid::default();
        return;
    }
    *pbytes += buf.len();
    t.partial = Some(buf);
}

/// Processes a complete operation (item format or region).
fn item(t: &mut Tid, d: &[u8], lsn: u64, end: End, out: &mut HashMap<u64, Logged>) {
    if t.left > 0 {
        t.left -= 1;
        t.region += 1;
        if let Some((ino, fields, dsize)) = t.inode {
            if t.region == 1 {
                core(d, ino, lsn, end, out);
            } else if t.region == 2 && fields & ILOG_DEXT != 0 && dsize > 0 {
                let exts = extents(d);
                if !exts.is_empty() {
                    let e = out.entry(ino).or_default();
                    if lsn >= e.ext_lsn {
                        e.ext_lsn = lsn;
                        e.exts = exts;
                    }
                }
            }
        }
        if t.left == 0 {
            t.inode = None;
        }
        return;
    }
    // New item: type and number of regions (incl. this one) in host order.
    let ty = end.u16(d, 0);
    if d.len() < 4 || !(0x1230..=0x1250).contains(&ty) {
        return;
    }
    let size = end.u16(d, 2);
    t.left = size.saturating_sub(1);
    t.region = 0;
    // xfs_inode_log_format: type, size, fields (4), asize (8), dsize (10), inode (16).
    t.inode =
        (ty == LI_INODE && d.len() >= 24).then(|| (end.u64(d, 16), end.u32(d, 4), end.u16(d, 10)));
}

/// Takes over a logged inode core if it is newer.
fn core(d: &[u8], ino: u64, lsn: u64, end: End, out: &mut HashMap<u64, Logged>) {
    // v1/v2 core: 96 bytes (without di_next_unlinked), v3: 176 bytes.
    if end.u16(d, 0) != INODE_MAGIC || d.len() < 96 {
        return;
    }
    let version = d[4];
    if version == 3 && (d.len() < 176 || end.u64(d, 152) != ino) {
        return;
    }
    let mode = end.u16(d, 2);
    if mode & super::S_IFMT != super::S_IFREG || out.len() >= MAX_ITEMS {
        return;
    }
    let size = end.u64(d, 56);
    let e = out.entry(ino).or_default();
    // The size only from states before truncation (deletion sets it to 0).
    if lsn >= e.core_lsn && (size > 0 || e.size == 0) {
        e.core_lsn = lsn;
        e.mode = mode;
        e.size = size;
        e.version = version;
        e.flags2 = if version == 3 { end.u64(d, 120) } else { 0 };
        let bigtime = e.flags2 & super::DIFLAG2_BIGTIME != 0;
        for (i, off) in [32usize, 40, 48, 144].into_iter().enumerate() {
            e.times[i] = if bigtime {
                end.u64(d, off)
            } else {
                // Classic: seconds and nanoseconds, 32 bits each, in host order.
                end.u32(d, off) as u64
            };
        }
    }
}

/// Extent list from a data fork region (on-disk format).
fn extents(d: &[u8]) -> Vec<Ext> {
    sub(d, 0, d.len() / 16 * 16)
        .as_chunks::<16>()
        .0
        .iter()
        .map(parse_ext)
        .collect()
}
