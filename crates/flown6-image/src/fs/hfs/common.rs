//! Pieces shared by the HFS and HFS+ readers (same on-disk meaning in both formats).

/// Seconds from 1904-01-01 (HFS epoch) to 1970-01-01.
const HFS_EPOCH_OFFSET: i64 = 2_082_844_800;

/// Catalog child of a folder.
pub(in crate::fs) enum Child {
    Folder(u32),
    File(u32),
}

/// HFS/HFS+ time (seconds since 1904; local time on HFS, UTC on HFS+) to Unix seconds,
/// without zone correction; 0 means unset.
pub(in crate::fs) fn hfs_time(t: u32) -> Option<i64> {
    (t != 0).then(|| t as i64 - HFS_EPOCH_OFFSET)
}

/// Name as macOS shows it at the POSIX level: HFS and HFS+ allow `/` in names (typed in the
/// Finder) and forbid `:`; the kernel swaps the two.
pub(in crate::fs) fn posix_name(name: &str) -> String {
    name.replace('/', ":")
}

/// Appends the bits of a B-tree map record (MSB first, 1 = node used) to `used` from position
/// `bit`, stopping at the end of `used`.
pub(in crate::fs) fn add_map_bits(used: &mut [bool], bit: &mut usize, bytes: &[u8]) {
    for &b in bytes {
        for k in 0..8 {
            let Some(slot) = used.get_mut(*bit) else {
                return;
            };
            *slot = b & (0x80 >> k) != 0;
            *bit += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_helpers() {
        assert_eq!(hfs_time(0), None);
        assert_eq!(hfs_time(2_082_844_800), Some(0));
        assert_eq!(posix_name("a/b"), "a:b");
        let mut used = vec![false; 10];
        let mut bit = 0;
        add_map_bits(&mut used, &mut bit, &[0b1010_0000, 0xFF, 0xFF]);
        assert_eq!(bit, 10);
        assert_eq!(&used[..4], &[true, false, true, false]);
        assert!(used[8] && used[9]);
    }
}
