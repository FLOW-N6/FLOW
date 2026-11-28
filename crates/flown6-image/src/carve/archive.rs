//! Archives with checksums over the headers: 7z, RAR 4 and RAR 5. Sources: `7zFormat.txt` (LZMA
//! SDK), "RAR 5.0 archive format" and the technical note on the RAR 4 format (`technote.txt`).

use super::{Outcome, Src};

/// 7z: start header (CRC over offset, size and CRC of the next header), length = 32 + offset +
/// size of the next header; its CRC must match.
pub(super) fn sevenz(s: &mut Src<'_>) -> Outcome {
    /// The next header is a directory, not data content.
    const MAX_HEADER: u64 = 1 << 30;
    let Some(h) = s.get(0, 32).map(<[u8]>::to_vec) else {
        return Outcome::No;
    };
    let le32 = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    let le64 = |i: usize| u64::from(le32(i)) | u64::from(le32(i + 4)) << 32;
    if h[6] != 0 || crc32fast::hash(&h[12..32]) != le32(8) {
        return Outcome::No;
    }
    let (next_off, next_size, next_crc) = (le64(12), le64(20), le32(28));
    // Empty archive (only the start header): nothing to get.
    if next_size == 0 || next_off > 1 << 46 || next_size > MAX_HEADER {
        return Outcome::No;
    }
    let start = 32 + next_off;
    let end = start + next_size;
    if end > s.limit {
        return Outcome::Open;
    }
    // Header (0x01) or packed header (0x17).
    if !matches!(s.u8(start), Some(0x01 | 0x17)) {
        return Outcome::Open;
    }
    match s.crc32(start, end) {
        Some(crc) if crc == next_crc => Outcome::Complete(end),
        _ => Outcome::Open,
    }
}

/// RAR: block chain with checksums over every header up to the end-of-archive block. Archives with
/// encrypted headers cannot be traversed and count as a fragment.
pub(super) fn rar(s: &mut Src<'_>) -> Outcome {
    if s.starts(0, b"Rar!\x1a\x07\x01\0") {
        rar5(s)
    } else {
        rar4(s)
    }
}

const MAX_BLOCKS: u32 = 1 << 22;

fn rar4(s: &mut Src<'_>) -> Outcome {
    const MAIN: u8 = 0x73;
    const FILE: u8 = 0x74;
    const NEWSUB: u8 = 0x7A;
    const END: u8 = 0x7B;
    let mut off = 7u64;
    let mut blocks = 0u32;
    let stop = |off: u64, blocks: u32| {
        // Only the main header without a single file header is not a usable find.
        if blocks >= 2 {
            Outcome::Checked(off)
        } else {
            Outcome::No
        }
    };
    while blocks < MAX_BLOCKS {
        let Some(h) = s.get(off, 7) else { break };
        let (ty, size) = (h[2], usize::from(u16::from_le_bytes([h[5], h[6]])));
        if size < 7 || !(0x72..=END).contains(&ty) || (blocks == 0) != (ty == MAIN) {
            break;
        }
        let Some(h) = s.get(off, size) else { break };
        let crc = u16::from_le_bytes([h[0], h[1]]);
        let flags = u16::from_le_bytes([h[3], h[4]]);
        if crc32fast::hash(&h[2..]) as u16 != crc {
            break;
        }
        if ty == MAIN && flags & 0x0080 != 0 {
            // Encrypted headers.
            return Outcome::Open;
        }
        let le32 = |i: usize| {
            h.get(i..i + 4)
                .map(|b| u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
        };
        let mut data = 0u64;
        if flags & 0x8000 != 0 || matches!(ty, FILE | NEWSUB) {
            let Some(low) = le32(7) else { break };
            data = low;
            if matches!(ty, FILE | NEWSUB) && flags & 0x0100 != 0 {
                let Some(high) = le32(32) else { break };
                data |= high << 32;
            }
        }
        let Some(next) = (off + size as u64).checked_add(data) else {
            break;
        };
        off = next;
        blocks += 1;
        if ty == END {
            return Outcome::Complete(off);
        }
    }
    stop(off, blocks)
}

/// Variable-length number (7 bits per byte, least significant first): (value, length in bytes).
fn vint(s: &mut Src<'_>, off: u64) -> Option<(u64, u64)> {
    let mut v = 0u64;
    for i in 0..10u64 {
        let b = s.u8(off + i)?;
        v |= u64::from(b & 0x7F).checked_shl(7 * i as u32)?;
        if b & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

fn rar5(s: &mut Src<'_>) -> Outcome {
    const MAX_HEADER: u64 = 2 << 20;
    let mut off = 8u64;
    let mut blocks = 0u32;
    // (next block, type) or `None` if the block is not valid.
    let block = |s: &mut Src<'_>, off: u64| -> Option<(u64, u64)> {
        let crc = s.le32(off)?;
        let (size, n) = vint(s, off + 4)?;
        if size == 0 || size > MAX_HEADER {
            return None;
        }
        let body = off + 4 + n;
        let end = body + size;
        if s.crc32(off + 4, end)? as u64 != crc {
            return None;
        }
        let (ty, a) = vint(s, body)?;
        let (flags, b) = vint(s, body + a)?;
        let mut p = body + a + b;
        if flags & 1 != 0 {
            p += vint(s, p)?.1;
        }
        let data = if flags & 2 != 0 { vint(s, p)?.0 } else { 0 };
        Some((end.checked_add(data)?, ty))
    };
    while blocks < MAX_BLOCKS {
        let Some((next, ty)) = block(s, off) else {
            break;
        };
        match (blocks, ty) {
            // Encrypted headers.
            (_, 4) => return Outcome::Open,
            (0, 1) | (1.., 2 | 3) => {}
            (1.., 5) => return Outcome::Complete(next),
            _ => break,
        }
        off = next;
        blocks += 1;
    }
    if blocks >= 2 {
        Outcome::Checked(off)
    } else {
        Outcome::No
    }
}
