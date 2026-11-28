//! BSD disklabel (FreeBSD, NetBSD, OpenBSD), after the structure description in
//! `sys/disklabel.h` (FreeBSD, BSD license) and the manual pages disklabel(5) of NetBSD
//! and OpenBSD.
//!
//! - Magic 0x82564557 in `d_magic` (offset 0) and `d_magic2` (offset 132), little- or
//!   big-endian; searched in sector 1 (offset 512, i386/amd64 of all three BSDs) and at
//!   offset 64 (sector 0, some NetBSD ports). The checksum (XOR of all 16-bit words of the
//!   label incl. partitions = 0) must match.
//! - `d_npartitions` entries of 16 bytes each from offset 148: `p_size`, `p_offset`, `p_fstype`
//!   (offset 12). OpenBSD labels of version 1 (`d_version` at 114) have 48-bit values:
//!   `p_offseth`/`p_sizeh` (offset 8/10).
//! - Partition `c` (FreeBSD, OpenBSD: whole slice or disk; NetBSD: the BSD slice) and,
//!   on NetBSD, `d` (whole disk if it contains `c`) as well as unused ones (`fstype` 0)
//!   are left out.
//! - Offsets: relative to the slice (newer FreeBSD) or absolute to the disk (NetBSD, OpenBSD,
//!   older FreeBSD). The function only sees the slice. Rule: if the offset of `c` is ≠ 0,
//!   it is the slice start (FreeBSD/NetBSD) and all offsets are shifted by it. If
//!   it is 0 and the partitions do not fit into the slice, OpenBSD's `d_bstart` (start
//!   of the usable area = slice start) is the base. Whatever then lies outside is dropped.

use super::Partition;
use crate::BlockDevice;

const MAGIC: u32 = 0x8256_4557;
const MAX_PARTITIONS: usize = 64;
const PART_OFF: usize = 148;
const RAW_PART: usize = 2; // 'c'

/// Reads the table; `None` if none is detected. Boundaries are clipped to the device size,
/// indices are 1-based (a = 1, b = 2, …).
pub(crate) fn read(dev: &dyn BlockDevice) -> Option<Vec<Partition>> {
    let len = (PART_OFF + 16 * MAX_PARTITIONS) as u64;
    [512u64, 64].into_iter().find_map(|off| {
        let avail = dev.size().checked_sub(off)?.min(len) as usize;
        let buf = super::read(dev, off, avail)?;
        parse(&buf, dev.size())
    })
}

/// Reads a value in the label's byte order.
struct Rd<'a> {
    b: &'a [u8],
    big: bool,
}

impl Rd<'_> {
    fn u16(&self, off: usize) -> u64 {
        let Some(s) = self.b.get(off..off + 2) else {
            return 0;
        };
        let a = [s[0], s[1]];
        (if self.big {
            u16::from_be_bytes(a)
        } else {
            u16::from_le_bytes(a)
        }) as u64
    }
    fn u32(&self, off: usize) -> u64 {
        let Some(s) = self.b.get(off..off + 4) else {
            return 0;
        };
        let a = [s[0], s[1], s[2], s[3]];
        (if self.big {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        }) as u64
    }
}

/// Partition `i` of the label: (offset, size, fstype) in sectors.
fn part(r: &Rd<'_>, i: usize, wide: bool) -> (u64, u64, u8) {
    let o = PART_OFF + 16 * i;
    let (mut size, mut off) = (r.u32(o), r.u32(o + 4));
    if wide {
        off |= r.u16(o + 8) << 32;
        size |= r.u16(o + 10) << 32;
    }
    (off, size, r.b.get(o + 12).copied().unwrap_or(0))
}

fn parse(b: &[u8], dev_size: u64) -> Option<Vec<Partition>> {
    let big = if b.get(0..4)? == MAGIC.to_le_bytes() && b.get(132..136)? == MAGIC.to_le_bytes() {
        false
    } else if b.get(0..4)? == MAGIC.to_be_bytes() && b.get(132..136)? == MAGIC.to_be_bytes() {
        true
    } else {
        return None;
    };
    let r = Rd { b, big };
    let n = r.u16(138) as usize;
    if n == 0 || n > MAX_PARTITIONS {
        return None;
    }
    let end = PART_OFF + 16 * n;
    let label = b.get(..end)?;
    // Checksum: XOR of all 16-bit words (incl. d_checksum) yields 0.
    if label
        .as_chunks::<2>()
        .0
        .iter()
        .fold(0u16, |x, w| x ^ u16::from_ne_bytes(*w))
        != 0
    {
        return None;
    }
    let secsize = match r.u32(40) {
        s @ (512 | 1024 | 2048 | 4096) => s,
        _ => 512,
    };
    // OpenBSD: d_version 1 = 48-bit addressing.
    let wide = r.u16(114) == 1;
    let slice = dev_size / secsize;
    let raw = (n > RAW_PART).then(|| part(&r, RAW_PART, wide));
    let netbsd_whole = |i: usize, off: u64, size: u64| {
        // NetBSD i386: 'd' = whole disk, contains 'c'.
        i == 3
            && raw.is_some_and(|(co, cs, _)| {
                off <= co && off.saturating_add(size) >= co.saturating_add(cs)
            })
    };
    let data: Vec<(usize, u64, u64, u8)> = (0..n)
        .filter(|&i| i != RAW_PART)
        .map(|i| {
            let (o, s, t) = part(&r, i, wide);
            (i, o, s, t)
        })
        .filter(|&(i, o, s, t)| t != 0 && s != 0 && !netbsd_whole(i, o, s))
        .collect();
    let mut base = raw.map_or(0, |(o, _, _)| o);
    if base == 0 && data.iter().any(|&(_, o, s, _)| o.saturating_add(s) > slice) && wide {
        let bstart = r.u32(80) | (r.u16(76) << 32);
        if bstart > 0 {
            base = bstart;
        }
    }
    let mut out = Vec::new();
    for (i, off, size, t) in data {
        let Some(rel) = off.checked_sub(base) else {
            continue;
        };
        if rel >= slice {
            continue;
        }
        out.push(Partition {
            index: i as u32 + 1,
            start: rel * secsize,
            len: size.min(slice - rel) * secsize,
            name: (i < 26).then(|| char::from(b'a' + i as u8).to_string()),
            type_guid: None,
            mbr_type: None,
            type_name: Some(fstype_name(t)),
        });
    }
    Some(out)
}

/// Names of the file system types (`fstypenames`), as far as they are the same in the three BSDs.
fn fstype_name(t: u8) -> String {
    let s = match t {
        1 => "swap",
        2 => "Version 6",
        3 => "Version 7",
        4 => "System V",
        5 => "4.1BSD",
        6 => "Eighth Edition",
        7 => "4.2BSD",
        8 => "MSDOS",
        9 => "4.4LFS",
        10 => "unknown",
        11 => "HPFS",
        12 => "ISO9660",
        13 => "boot",
        17 => "ext2fs",
        _ => return format!("fstype-{t}"),
    };
    s.to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::MemDevice;

    /// Partition in the label: (offset, size, fstype); 48-bit parts on OpenBSD.
    pub(crate) fn label(
        parts: &[(u64, u64, u8)],
        big: bool,
        openbsd_bstart: Option<u64>,
    ) -> Vec<u8> {
        let n = parts.len();
        let mut l = vec![0u8; PART_OFF + 16 * n];
        let put32 = |l: &mut [u8], o: usize, v: u32| {
            let b = if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            };
            l[o..o + 4].copy_from_slice(&b);
        };
        let put16 = |l: &mut [u8], o: usize, v: u16| {
            let b = if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            };
            l[o..o + 2].copy_from_slice(&b);
        };
        put32(&mut l, 0, MAGIC);
        put32(&mut l, 132, MAGIC);
        put32(&mut l, 40, 512);
        put16(&mut l, 138, n as u16);
        if let Some(bs) = openbsd_bstart {
            put16(&mut l, 114, 1);
            put32(&mut l, 80, bs as u32);
            put16(&mut l, 76, (bs >> 32) as u16);
        }
        for (i, &(off, size, t)) in parts.iter().enumerate() {
            let o = PART_OFF + 16 * i;
            put32(&mut l, o, size as u32);
            put32(&mut l, o + 4, off as u32);
            if openbsd_bstart.is_some() {
                put16(&mut l, o + 8, (off >> 32) as u16);
                put16(&mut l, o + 10, (size >> 32) as u16);
            }
            l[o + 12] = t;
        }
        fix_checksum(&mut l);
        l
    }

    /// Sets `d_checksum` so that the XOR of all words yields 0.
    pub(crate) fn fix_checksum(l: &mut [u8]) {
        let x = l
            .as_chunks::<2>()
            .0
            .iter()
            .fold(0u16, |x, w| x ^ u16::from_ne_bytes(*w));
        let c = u16::from_ne_bytes([l[136], l[137]]) ^ x;
        l[136..138].copy_from_slice(&c.to_ne_bytes());
    }

    fn dev(label_bytes: &[u8], at: usize, sectors: usize) -> MemDevice {
        let mut img = vec![0u8; sectors * 512];
        img[at..at + label_bytes.len()].copy_from_slice(label_bytes);
        MemDevice(img)
    }

    fn summary(p: &[Partition]) -> Vec<(u32, u64, u64, String, String)> {
        p.iter()
            .map(|p| {
                (
                    p.index,
                    p.start / 512,
                    p.len / 512,
                    p.name.clone().unwrap(),
                    p.type_name.clone().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn freebsd_relative() {
        // a: UFS from 16, b: swap, c: whole slice, d: unused, e: MSDOS
        let l = label(
            &[
                (16, 100, 7),
                (116, 50, 1),
                (0, 1000, 0),
                (0, 0, 0),
                (166, 2000, 8),
            ],
            false,
            None,
        );
        let p = read(&dev(&l, 512, 1000)).unwrap();
        assert_eq!(
            summary(&p),
            vec![
                (1, 16, 100, "a".into(), "4.2BSD".into()),
                (2, 116, 50, "b".into(), "swap".into()),
                (5, 166, 834, "e".into(), "MSDOS".into()),
            ]
        );
    }

    #[test]
    fn netbsd_absolute_big_endian_at_64() {
        // Slice starts at sector 63 of the disk; c = slice, d = whole disk.
        let l = label(
            &[(63, 200, 7), (263, 100, 1), (63, 1000, 0), (0, 1063, 7)],
            true,
            None,
        );
        let p = read(&dev(&l, 64, 1000)).unwrap();
        assert_eq!(
            summary(&p),
            vec![
                (1, 0, 200, "a".into(), "4.2BSD".into()),
                (2, 200, 100, "b".into(), "swap".into()),
            ]
        );
    }

    #[test]
    fn openbsd_48bit_absolute() {
        // c = whole disk (offset 0), partitions absolute from slice start 2048.
        let l = label(
            &[
                (2048 + 64, 500, 7),
                (0, 0, 0),
                (0, 1 << 33, 0),
                (2048 + 564, 400, 17),
            ],
            false,
            Some(2048),
        );
        let p = read(&dev(&l, 512, 1000)).unwrap();
        assert_eq!(
            summary(&p),
            vec![
                (1, 64, 500, "a".into(), "4.2BSD".into()),
                (4, 564, 400, "d".into(), "ext2fs".into()),
            ]
        );
    }

    #[test]
    fn bad_checksum_or_magic() {
        let mut l = label(&[(16, 100, 7)], false, None);
        l[148] ^= 1;
        assert!(read(&dev(&l, 512, 100)).is_none());
        let mut l = label(&[(16, 100, 7)], false, None);
        l[132] ^= 1;
        assert!(read(&dev(&l, 512, 100)).is_none());
        assert!(read(&MemDevice(vec![0u8; 100])).is_none());
    }

    #[test]
    fn garbage_never_panics() {
        let mut seed = 0x5EED_1234u32;
        for _ in 0..300 {
            let mut l = label(
                &[(16, 100, 7), (0, 0, 0), (0, 1000, 0)],
                seed & 1 == 0,
                None,
            );
            for b in l.iter_mut().skip(140) {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                *b = (seed >> 16) as u8;
            }
            fix_checksum(&mut l);
            let _ = read(&dev(&l, 512, 50));
            l[138] = 0xFF;
            let _ = read(&dev(&l, 512, 50));
        }
    }
}
