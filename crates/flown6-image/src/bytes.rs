//! Panic-free reading of fixed-size integers from byte slices, shared by all readers of the
//! crate (file systems, containers, volume managers, encryption).
//!
//! The plain functions return 0 outside the slice (parsers that validate structure elsewhere);
//! [`opt`] has the same readers returning `None` outside the slice (parsers that must tell a
//! short buffer from a zero value).

macro_rules! int_reader {
    ($name:ident, $t:ty, $conv:ident) => {
        /// Reads a value at `off`; outside the buffer 0 (no panic).
        #[inline]
        pub(crate) fn $name(b: &[u8], off: usize) -> $t {
            opt::$name(b, off).unwrap_or(0)
        }
    };
}

int_reader!(le16, u16, from_le_bytes);
int_reader!(le32, u32, from_le_bytes);
int_reader!(le64, u64, from_le_bytes);
int_reader!(be16, u16, from_be_bytes);
int_reader!(be32, u32, from_be_bytes);
int_reader!(be64, u64, from_be_bytes);

/// Byte at `off` or 0.
#[inline]
pub(crate) fn u8_at(b: &[u8], off: usize) -> u8 {
    b.get(off).copied().unwrap_or(0)
}

/// The readers with `None` outside the slice.
pub(crate) mod opt {
    macro_rules! opt_reader {
        ($name:ident, $t:ty, $conv:ident) => {
            /// Reads a value at `off`; `None` if the slice is too short.
            #[inline]
            pub(crate) fn $name(b: &[u8], off: usize) -> Option<$t> {
                const N: usize = std::mem::size_of::<$t>();
                let s = b.get(off..off.checked_add(N)?)?;
                let mut a = [0u8; N];
                a.copy_from_slice(s);
                Some(<$t>::$conv(a))
            }
        };
    }

    opt_reader!(le16, u16, from_le_bytes);
    opt_reader!(le32, u32, from_le_bytes);
    opt_reader!(le64, u64, from_le_bytes);
    opt_reader!(be16, u16, from_be_bytes);
    opt_reader!(be32, u32, from_be_bytes);
    opt_reader!(be64, u64, from_be_bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_are_panic_free() {
        let b = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(le16(&b, 0), 0x0201);
        assert_eq!(be32(&b, 4), 0x0506_0708);
        assert_eq!(le64(&b, 0), 0x0807_0605_0403_0201);
        assert_eq!(le32(&b, 6), 0);
        assert_eq!(be64(&b, usize::MAX), 0);
        assert_eq!(u8_at(&b, 8), 0);
        assert_eq!(opt::le16(&b, 7), None);
        assert_eq!(opt::be16(&b, 6), Some(0x0708));
        assert_eq!(opt::le32(&b, usize::MAX - 1), None);
    }
}
