//! Bounds-checked little-endian reads, GUIDs and the identifiers of the revision store
//! (MS-ONESTORE 2.2.1 ExtendedGUID, 2.2.2 CompactID).

use std::fmt;

/// A GUID as stored (MS-DTYP: Data1 u32, Data2 u16, Data3 u16 little endian, Data4 as bytes).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    /// From the registry form `{7B5C52E4-D88C-4DA7-AEB1-5378D02996D3}` (for constants).
    pub const fn from_fields(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
        let a = d1.to_le_bytes();
        let b = d2.to_le_bytes();
        let c = d3.to_le_bytes();
        Guid([
            a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d4[0], d4[1], d4[2], d4[3], d4[4],
            d4[5], d4[6], d4[7],
        ])
    }

    pub fn is_nil(&self) -> bool {
        self.0 == [0; 16]
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        write!(
            f,
            "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            u16::from_le_bytes([b[4], b[5]]),
            u16::from_le_bytes([b[6], b[7]]),
            b[8],
            b[9],
            b[10],
            b[11],
            b[12],
            b[13],
            b[14],
            b[15]
        )
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// ExtendedGUID: a GUID and a number; identifies objects, object spaces and revisions.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Debug)]
pub struct ExGuid {
    pub guid: Guid,
    pub n: u32,
}

impl ExGuid {
    pub fn is_nil(&self) -> bool {
        self.guid.is_nil() && self.n == 0
    }
}

impl fmt::Display for ExGuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.guid, self.n)
    }
}

/// CompactID: `n` and an index into the global identification table of the revision or
/// object group it is used in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CompactId {
    pub n: u8,
    pub index: u32,
}

impl CompactId {
    pub fn from_u32(v: u32) -> CompactId {
        CompactId {
            n: (v & 0xFF) as u8,
            index: v >> 8,
        }
    }
}

/// Cursor over a byte slice; every read returns `None` past the end instead of panicking.
#[derive(Clone)]
pub struct Rd<'a> {
    pub d: &'a [u8],
    pub pos: usize,
}

impl<'a> Rd<'a> {
    pub fn new(d: &'a [u8]) -> Rd<'a> {
        Rd { d, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.d.len().saturating_sub(self.pos)
    }

    pub fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let b = self.d.get(self.pos..end)?;
        self.pos = end;
        Some(b)
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.bytes(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64(&mut self) -> Option<u64> {
        let b = self.bytes(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Some(u64::from_le_bytes(a))
    }

    pub fn guid(&mut self) -> Option<Guid> {
        let b = self.bytes(16)?;
        let mut a = [0u8; 16];
        a.copy_from_slice(b);
        Some(Guid(a))
    }

    pub fn exguid(&mut self) -> Option<ExGuid> {
        Some(ExGuid {
            guid: self.guid()?,
            n: self.u32()?,
        })
    }

    pub fn compact_id(&mut self) -> Option<CompactId> {
        self.u32().map(CompactId::from_u32)
    }
}

/// `len` bytes from `off` of `data`, `None` if out of range.
pub fn slice(data: &[u8], off: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(off).ok()?;
    let end = start.checked_add(usize::try_from(len).ok()?)?;
    data.get(start..end)
}

/// UTF-16LE text up to the first U+0000, vertical tab (OneNote's soft line break) as a newline.
pub fn utf16(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units).replace('\u{000B}', "\n")
}

/// Single-byte text in Windows-1252 (`TextExtendedAscii`, MS-ONE 2.2.6) up to the first NUL.
pub fn ansi(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let (s, _, _) = encoding_rs::WINDOWS_1252.decode(&b[..end]);
    s.replace('\u{000B}', "\n")
}

/// Seconds since 1980-01-01 (Time32, MS-ONE 2.3.1) as Unix seconds; `None` for 0 (not set).
pub fn time32(v: u32) -> Option<i64> {
    (v != 0).then(|| i64::from(v) + 315_532_800)
}

/// FILETIME (100 ns since 1601) as Unix seconds; `None` for 0 and implausible values.
pub fn filetime(v: u64) -> Option<i64> {
    const EPOCH_DIFF: i64 = 11_644_473_600;
    if v == 0 || v == u64::MAX {
        return None;
    }
    let secs = i64::try_from(v / 10_000_000).ok()? - EPOCH_DIFF;
    // Before 1980 or after 2200: not a time stamp written by OneNote.
    (315_532_800..7_258_118_400).contains(&secs).then_some(secs)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn guid_display_matches_registry_form() {
        let g = Guid::from_fields(
            0x7B5C_52E4,
            0xD88C,
            0x4DA7,
            [0xAE, 0xB1, 0x53, 0x78, 0xD0, 0x29, 0x96, 0xD3],
        );
        assert_eq!(g.0[..4], [0xE4, 0x52, 0x5C, 0x7B]);
        assert_eq!(g.to_string(), "{7B5C52E4-D88C-4DA7-AEB1-5378D02996D3}");
    }

    #[test]
    fn reads_stop_at_the_end() {
        let mut r = Rd::new(&[1, 2, 3]);
        assert_eq!(r.u16(), Some(0x0201));
        assert_eq!(r.u16(), None);
        assert_eq!(r.u8(), Some(3));
        assert_eq!(slice(&[0; 4], 2, 3), None);
        assert_eq!(slice(&[0; 4], u64::MAX, 1), None);
    }

    #[test]
    fn text_and_times() {
        assert_eq!(utf16(b"A\0b\0\0\0x\0"), "Ab");
        assert_eq!(ansi(b"Gr\xfcn\0x"), "Grün");
        assert_eq!(time32(0), None);
        assert_eq!(time32(1), Some(315_532_801));
        assert_eq!(filetime(0), None);
        assert_eq!(
            filetime(116_444_736_000_000_000 + 400_000_000 * 10_000_000),
            Some(400_000_000)
        );
    }
}
