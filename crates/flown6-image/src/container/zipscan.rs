//! Recovery of zip entries from their local file headers, for archives whose central directory
//! is damaged or missing (cut-off copy, truncated download, overwritten end).
//!
//! The scan starts at the first local header and walks the archive header by header. Sizes come
//! from the local header (zip64 extra field if needed); an entry with a data descriptor (flag
//! bit 3, sizes unknown in the header) ends where a descriptor follows whose compressed size
//! matches the distance from the data start (with or without the optional signature, 32- or
//! 64-bit sizes). The scan stops at the first entry it cannot follow (no header signature,
//! entry beyond the end of the file, no matching descriptor) and notes this as a warning; all
//! entries before it stay readable.

use super::archive::{Unreadable, ZipMember, zip_method};
use super::util::{PosRead, pread};
use crate::bytes::le64;

/// Header signatures.
const LOCAL: &[u8; 4] = b"PK\x03\x04";
const CENTRAL: &[u8; 4] = b"PK\x01\x02";
const END: &[u8; 4] = b"PK\x05\x06";
const END64: &[u8; 4] = b"PK\x06\x06";
const DESCRIPTOR: &[u8; 4] = b"PK\x07\x08";

/// At most this many entries (as for other containers).
const MAX_ENTRIES: usize = 10_000_000;

/// An entry recovered from its local header.
pub(crate) struct Scanned {
    /// Name as stored (not yet normalised).
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) mtime: Option<i64>,
    /// `mtime` comes from the MS-DOS date/time field only: local time of the writer, zone
    /// unknown (ADR 0088); `false` if an extra field gave UTC.
    pub(crate) mtime_local: bool,
    /// Location for reading, or why the entry cannot be read.
    pub(crate) member: std::result::Result<ZipMember, Unreadable>,
}

// Zip fields widened to u64 (`crate::bytes` readers, 0 outside the buffer).
fn le16(b: &[u8], at: usize) -> u64 {
    u64::from(crate::bytes::le16(b, at))
}

fn le32(b: &[u8], at: usize) -> u64 {
    u64::from(crate::bytes::le32(b, at))
}

/// Modification time in UTC from the extra fields of a local or central header: the extended
/// timestamp (0x5455 "UT": flag byte, then the modification time in Unix seconds if bit 0 is set;
/// the central directory stores only that one) or, failing that, the NTFS extra field (0x000a:
/// 4 reserved bytes, then tagged attributes; tag 1 holds mtime, atime, ctime as FILETIME).
/// `None` if neither is present: then only the MS-DOS field (local time) is left.
pub(crate) fn extra_utc_mtime(extra: &[u8]) -> Option<i64> {
    let (mut ut, mut ntfs) = (None, None);
    let mut p = 0usize;
    while p + 4 <= extra.len() {
        let id = le16(extra, p);
        let n = le16(extra, p + 2) as usize;
        let Some(body) = extra.get(p + 4..p + 4 + n) else {
            break;
        };
        match id {
            0x5455 if body.len() >= 5 && body[0] & 1 != 0 => ut = Some(le32(body, 1) as i64),
            0x000a => {
                let mut q = 4usize;
                while q + 4 <= body.len() {
                    let (tag, sz) = (le16(body, q), le16(body, q + 2) as usize);
                    if tag == 1 && sz >= 24 && q + 4 + 8 <= body.len() {
                        let ft = le64(body, q + 4);
                        if ft != 0 {
                            ntfs = Some((ft / 10_000_000) as i64 - 11_644_473_600);
                        }
                    }
                    q += 4 + sz;
                }
            }
            _ => {}
        }
        p += 4 + n;
    }
    ut.or(ntfs)
}

/// MS-DOS date and time → Unix seconds (local time of the writer, taken as UTC like the zip
/// library does).
fn dos_time(time: u64, date: u64) -> Option<i64> {
    let (y, m, d) = (
        1980 + (date >> 9) as i64,
        ((date >> 5) & 15) as i64,
        (date & 31) as i64,
    );
    if !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    let days = crate::fs::util::days_from_civil(y, m, d);
    Some(
        days * 86_400
            + (time >> 11) as i64 * 3600
            + ((time >> 5) & 63) as i64 * 60
            + (time & 31) as i64 * 2,
    )
}

/// Reads up to `n` bytes at `at` (relative to `base`); shorter at the end of the archive.
fn read<R: PosRead + ?Sized>(data: &R, base: u64, len: u64, at: u64, n: usize) -> Vec<u8> {
    let n = n.min(usize::try_from(len.saturating_sub(at)).unwrap_or(usize::MAX));
    let mut v = vec![0u8; n];
    let got = pread(data, base + at, &mut v).unwrap_or(0);
    v.truncate(got);
    v
}

/// End of an entry with a data descriptor: `(compressed size, uncompressed size, crc, end of
/// the descriptor)`, all relative to the archive. Searches forward from `start` (the data start).
fn find_descriptor<R: PosRead + ?Sized>(
    data: &R,
    base: u64,
    len: u64,
    start: u64,
) -> Option<(u64, u64, u32, u64)> {
    const CHUNK: usize = 1 << 20;
    let mut off = start;
    while off < len {
        let buf = read(data, base, len, off, CHUNK + 3);
        if buf.len() < 4 {
            return None;
        }
        let last = buf.len() - 3;
        let mut i = 0;
        while i < last {
            let Some(p) = buf[i..last].iter().position(|&b| b == b'P') else {
                break;
            };
            i += p;
            let q = off + i as u64;
            let sig = &buf[i..i + 4];
            if sig == DESCRIPTOR {
                let d = read(data, base, len, q, 24);
                let dist = q - start;
                if le32(&d, 8) == dist && d.len() >= 16 {
                    return Some((dist, le32(&d, 12), le32(&d, 4) as u32, q + 16));
                }
                if le64(&d, 8) == dist && d.len() >= 24 {
                    return Some((dist, le64(&d, 16), le32(&d, 4) as u32, q + 24));
                }
            } else if sig == LOCAL || sig == CENTRAL || sig == END || sig == END64 {
                // Descriptor without signature directly before the next header.
                if q >= start + 12 {
                    let d = read(data, base, len, q - 12, 12);
                    if le32(&d, 4) == q - 12 - start {
                        return Some((q - 12 - start, le32(&d, 8), le32(&d, 0) as u32, q));
                    }
                }
                if q >= start + 20 {
                    let d = read(data, base, len, q - 20, 20);
                    if le64(&d, 4) == q - 20 - start {
                        return Some((q - 20 - start, le64(&d, 12), le32(&d, 0) as u32, q));
                    }
                }
            }
            i += 1;
        }
        off += last as u64;
    }
    None
}

/// Walks the local headers of the archive in `data` (from `base`, length `len`). Problems are
/// appended to `warnings`.
pub(crate) fn scan<R: PosRead + ?Sized>(
    data: &R,
    base: u64,
    len: u64,
    warnings: &mut Vec<String>,
) -> Vec<Scanned> {
    let mut out = Vec::new();
    let mut pos = 0u64;
    while pos < len {
        let h = read(data, base, len, pos, 30);
        if h.len() < 4 || h[..4] != *LOCAL {
            let sig = h.get(..4).unwrap_or_default();
            if !(sig == CENTRAL || sig == END || sig == END64 || h.is_empty()) {
                warnings.push(format!(
                    "zip: no local file header at offset {pos} – recovery stops after {} entries",
                    out.len()
                ));
            }
            break;
        }
        if h.len() < 30 {
            warnings.push(format!("zip: local header at offset {pos} truncated"));
            break;
        }
        let flags = le16(&h, 6);
        let code = le16(&h, 8) as u16;
        let (mut csize, mut size) = (le32(&h, 18), le32(&h, 22));
        let mut crc = le32(&h, 14) as u32;
        let (nlen, xlen) = (le16(&h, 26), le16(&h, 28));
        let tail = read(data, base, len, pos + 30, (nlen + xlen) as usize);
        if (tail.len() as u64) < nlen + xlen {
            warnings.push(format!("zip: local header at offset {pos} truncated"));
            break;
        }
        let name = String::from_utf8_lossy(&tail[..nlen as usize]).into_owned();
        let extra = &tail[nlen as usize..];
        let utc = extra_utc_mtime(extra);
        let mtime_local = utc.is_none();
        let mtime = utc.or_else(|| dos_time(le16(&h, 10), le16(&h, 12)));
        let mut p = 0usize;
        while p + 4 <= extra.len() {
            let id = le16(extra, p);
            let n = le16(extra, p + 2) as usize;
            let Some(body) = extra.get(p + 4..p + 4 + n) else {
                break;
            };
            // zip64: uncompressed, then compressed size, each only if the header field is full.
            // (Timestamps 0x5455 and 0x000a: see `extra_utc_mtime`.)
            if id == 0x0001 {
                let mut k = 0;
                if size == 0xFFFF_FFFF && body.len() >= k + 8 {
                    size = le64(body, k);
                    k += 8;
                }
                if csize == 0xFFFF_FFFF && body.len() >= k + 8 {
                    csize = le64(body, k);
                }
            }
            p += 4 + n;
        }
        let start = pos + 30 + nlen + xlen;
        // Flag bit 3 with the sizes in the header after all (some writers, e.g. pyaff4, set the
        // flag but write no descriptor): taken when the next header follows right after the data.
        let header_sizes_fit = flags & 8 != 0
            && csize != 0
            && csize != 0xFFFF_FFFF
            && start.checked_add(csize).is_some_and(|e| {
                let sig = read(data, base, len, e, 4);
                e <= len && (sig == *LOCAL || sig == *CENTRAL || sig == *END || sig == *END64)
            });
        let end = if header_sizes_fit {
            start + csize
        } else if flags & 8 != 0 {
            match find_descriptor(data, base, len, start) {
                Some((c, s, r, e)) => {
                    (csize, size, crc) = (c, s, r);
                    e
                }
                None => {
                    warnings.push(format!(
                        "zip: end of entry {name} (data descriptor) not found – recovery stops \
                         after {} entries",
                        out.len()
                    ));
                    break;
                }
            }
        } else {
            match start.checked_add(csize) {
                Some(e) if e <= len => e,
                _ => {
                    warnings.push(format!(
                        "zip: entry {name} extends beyond the end of the archive (truncated) – \
                         recovery stops after {} entries",
                        out.len()
                    ));
                    break;
                }
            }
        };
        let member = if flags & 1 != 0 || code == 99 {
            Err(Unreadable::Encrypted(name.clone()))
        } else {
            zip_method(code, &name)
                .map(|method| ZipMember {
                    start,
                    csize,
                    size,
                    crc,
                    method,
                })
                .map_err(Unreadable::Method)
        };
        if !name.ends_with('/') {
            out.push(Scanned {
                name,
                size,
                mtime,
                mtime_local: mtime_local && mtime.is_some(),
                member,
            });
        }
        if out.len() >= MAX_ENTRIES {
            warnings.push(format!(
                "zip: more than {MAX_ENTRIES} entries – recovery stops"
            ));
            break;
        }
        pos = end;
    }
    out
}
