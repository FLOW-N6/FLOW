//! Little-endian field readers and UTF-16 decoding shared by the binary format parsers
//! (evtx, ESE, registry, lnk, prefetch, shimcache, USN journal). Every reader returns `None`
//! instead of panicking when the field lies (partly) outside the buffer, also for offsets near
//! `usize::MAX` taken from damaged length fields.

/// `N` bytes at offset `o`, or `None` if they are not all inside `b`.
fn field<const N: usize>(b: &[u8], o: usize) -> Option<[u8; N]> {
    b.get(o..o.checked_add(N)?)?.try_into().ok()
}

pub(crate) fn le16(b: &[u8], o: usize) -> Option<u16> {
    field(b, o).map(u16::from_le_bytes)
}

pub(crate) fn le32(b: &[u8], o: usize) -> Option<u32> {
    field(b, o).map(u32::from_le_bytes)
}

pub(crate) fn le64(b: &[u8], o: usize) -> Option<u64> {
    field(b, o).map(u64::from_le_bytes)
}

/// UTF-16LE → text, invalid code units replaced; an odd trailing byte is ignored. NULs are kept
/// (callers decide whether a string ends at the first NUL or only loses trailing ones).
pub(crate) fn utf16le(b: &[u8]) -> String {
    let u: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&u)
}

/// Like [`utf16le`], but the text ends at the first NUL code unit (C string semantics).
pub(crate) fn utf16le_z(b: &[u8]) -> String {
    let u: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&u)
}

/// Bytes as lowercase hex digits, without separators.
pub(crate) use flown6_catalog::hex;

/// Bytes as uppercase hex digits, without separators.
pub(crate) fn hex_upper(b: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(char::from(DIGITS[usize::from(x >> 4)]));
        s.push(char::from(DIGITS[usize::from(x & 0x0F)]));
    }
    s
}

/// Random read access (offset, length) for parsers that read selectively from large files
/// (PE version resources, crash dumps, encryption detection). Re-exported as `pe::At`,
/// `crashdump::At` and `encrypted::At`.
pub trait At {
    /// Total size in bytes.
    fn size(&self) -> u64;
    /// `len` bytes at `off`; `None` if (partly) outside or unreadable.
    fn at(&mut self, off: u64, len: usize) -> Option<Vec<u8>>;
}

/// In-memory data.
impl At for Vec<u8> {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn at(&mut self, off: u64, len: usize) -> Option<Vec<u8>> {
        let o = usize::try_from(off).ok()?;
        self.get(o..o.checked_add(len)?).map(<[u8]>::to_vec)
    }
}

/// [`At`] over a seekable stream of known size; a single read is at most `max` bytes (the
/// length comes from the file and must not allocate unbounded memory).
pub(crate) struct SeekAt<'a> {
    f: &'a mut dyn flown6_image::ReadSeek,
    size: u64,
    max: usize,
}

impl<'a> SeekAt<'a> {
    pub(crate) fn new(f: &'a mut dyn flown6_image::ReadSeek, size: u64, max: usize) -> Self {
        SeekAt { f, size, max }
    }
}

impl At for SeekAt<'_> {
    fn size(&self) -> u64 {
        self.size
    }
    fn at(&mut self, off: u64, len: usize) -> Option<Vec<u8>> {
        use std::io::SeekFrom;
        if off.checked_add(len as u64)? > self.size || len > self.max {
            return None;
        }
        self.f.seek(SeekFrom::Start(off)).ok()?;
        let mut b = vec![0u8; len];
        self.f.read_exact(&mut b).ok()?;
        Some(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_at_stays_inside_size_and_cap() {
        let mut c = std::io::Cursor::new((0u8..=255).collect::<Vec<u8>>());
        let mut r = SeekAt::new(&mut c, 256, 16);
        assert_eq!(r.size(), 256);
        assert_eq!(r.at(250, 6), Some(vec![250, 251, 252, 253, 254, 255]));
        assert_eq!(r.at(251, 6), None);
        assert_eq!(r.at(0, 17), None);
        assert_eq!(r.at(u64::MAX, 1), None);
        let mut v = vec![1u8, 2, 3];
        assert_eq!(v.at(1, 2), Some(vec![2, 3]));
        assert_eq!(v.at(2, 2), None);
        assert_eq!(v.at(u64::MAX, 0), None);
    }

    #[test]
    fn readers_stay_inside_the_buffer() {
        let b = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(le16(&b, 0), Some(0x0201));
        assert_eq!(le32(&b, 4), Some(0x0807_0605));
        assert_eq!(le64(&b, 0), Some(0x0807_0605_0403_0201));
        assert_eq!(le16(&b, 7), None);
        assert_eq!(le32(&b, usize::MAX - 1), None);
        assert_eq!(le64(&b, 1), None);
    }

    #[test]
    fn utf16_keeps_nuls_and_drops_odd_byte() {
        assert_eq!(utf16le(b"a\0b\0\0\0x"), "ab\0");
        assert_eq!(utf16le_z(b"a\0b\0\0\0c\0"), "ab");
    }

    #[test]
    fn hex_digits() {
        assert_eq!(hex(&[0x00, 0x0F, 0xA5]), "000fa5");
        assert_eq!(hex_upper(&[0x00, 0x0F, 0xA5]), "000FA5");
        assert_eq!(hex(&[]), "");
    }
}
