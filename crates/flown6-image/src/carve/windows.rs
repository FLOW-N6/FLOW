//! Windows artifacts with checksums in the header: event logs (EVTX) and registry hives
//! (`regf`). Sources: the public format descriptions "Windows XML Event Log (EVTX)
//! format" and "Windows NT Registry File (REGF) format specification" (libyal documentation).

use super::{Outcome, Src};

/// EVTX: file header `ElfFile` (4096 bytes, CRC-32 over the first 120), then chunks of
/// 64 KiB with `ElfChnk` and CRC-32 over the chunk header. Length = header + chunk count × 64 KiB.
pub(super) fn evtx(s: &mut Src<'_>) -> Outcome {
    const HEADER: u64 = 4096;
    const CHUNK: u64 = 65_536;
    const MAX_CHUNKS: u64 = 1 << 20;
    let Some(h) = s.get(0, 128) else {
        return Outcome::No;
    };
    let le16 = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
    let le32 = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
    if crc32fast::hash(&h[..120]) != le32(124)
        || le32(32) != 128
        || le16(38) != 3
        || le16(40) != 4096
    {
        return Outcome::No;
    }
    let count = u64::from(le16(42));
    // Not closed cleanly: the chunk count in the header can lag behind the state of the file;
    // then all valid chunks that follow directly count.
    let dirty = le32(120) & 1 != 0;
    let mut k = 0u64;
    while k < MAX_CHUNKS && (k < count || dirty) {
        let at = HEADER + k * CHUNK;
        if at + CHUNK > s.limit {
            s.short = true;
            break;
        }
        let Some(c) = s.get(at, 512) else { break };
        let mut crc = crc32fast::Hasher::new();
        crc.update(&c[..120]);
        crc.update(&c[128..512]);
        if &c[..8] != b"ElfChnk\0"
            || c[40..44] != 128u32.to_le_bytes()
            || c[124..128] != crc.finalize().to_le_bytes()
        {
            break;
        }
        k += 1;
    }
    match k {
        0 if s.short => Outcome::Open,
        0 => Outcome::No,
        k if k >= count => Outcome::Complete(HEADER + k * CHUNK),
        k => Outcome::Checked(HEADER + k * CHUNK),
    }
}

/// Registry hive: header `regf` (4096 bytes, XOR checksum over the first 508), then the chain
/// of hive bins (`hbin` with its own offset and size) that adds up to the size from the header.
pub(super) fn regf(s: &mut Src<'_>) -> Outcome {
    const HEADER: u64 = 4096;
    let Some(h) = s.get(0, 512) else {
        return Outcome::No;
    };
    let le32 = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let sum = match (0..127).fold(0u32, |x, i| x ^ le32(h, 4 * i)) {
        0 => 1,
        u32::MAX => u32::MAX - 1,
        x => x,
    };
    let (root, bins) = (u64::from(le32(h, 36)), u64::from(le32(h, 40)));
    if sum != le32(h, 508)
        || le32(h, 20) != 1
        || le32(h, 24) > 6
        || bins == 0
        || !bins.is_multiple_of(4096)
        || root + 8 > bins
    {
        return Outcome::No;
    }
    // Root key: allocated cell (negative size) with `nk`.
    match s.get(HEADER + root, 6) {
        Some(c) if c[3] & 0x80 != 0 && &c[4..6] == b"nk" => {}
        Some(_) => return Outcome::No,
        None => return Outcome::Open,
    }
    let mut off = 0u64;
    while off < bins {
        let Some(b) = s.get(HEADER + off, 12) else {
            break;
        };
        let size = u64::from(le32(b, 8));
        if &b[..4] != b"hbin"
            || u64::from(le32(b, 4)) != off
            || size == 0
            || !size.is_multiple_of(4096)
            || off + size > bins
        {
            break;
        }
        off += size;
    }
    let end = HEADER + bins;
    match off {
        0 if s.short => Outcome::Open,
        0 => Outcome::No,
        o if o == bins && end <= s.limit => Outcome::Complete(end),
        o if o == bins => Outcome::Open,
        o => Outcome::Checked(HEADER + o),
    }
}
