//! UDF basics: descriptor tag (ECMA-167 3/7.2), CRC, timestamps (1/7.3),
//! OSTA CS0 names (UDF 2.1.1/2.1.2) and addresses (lb_addr, short_ad, long_ad, ext_ad).

use super::super::util::{le16, le32, sub, u8_at};
use crate::fs::util::days_from_civil;

// Tag identifiers (ECMA-167 3/7.2.1 and 4/7.2.1).
pub(super) const TAG_AVDP: u16 = 2;
pub(super) const TAG_VDP: u16 = 3;
pub(super) const TAG_PD: u16 = 5;
pub(super) const TAG_LVD: u16 = 6;
pub(super) const TAG_TD: u16 = 8;
pub(super) const TAG_FSD: u16 = 256;
pub(super) const TAG_FID: u16 = 257;
pub(super) const TAG_AED: u16 = 258;
pub(super) const TAG_IE: u16 = 259;
pub(super) const TAG_TE: u16 = 260;
pub(super) const TAG_FE: u16 = 261;
pub(super) const TAG_USE: u16 = 263;
pub(super) const TAG_SBD: u16 = 264;
pub(super) const TAG_EFE: u16 = 266;

/// Identifier of the tag (0 if the buffer is too short).
pub(super) fn tag_id(d: &[u8]) -> u16 {
    le16(d, 0)
}

/// Checks the tag checksum (sum of bytes 0–3 and 5–15 modulo 256).
pub(super) fn tag_checksum_ok(d: &[u8]) -> bool {
    let Some(t) = d.get(..16) else {
        return false;
    };
    let sum = t
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 4)
        .fold(0u8, |s, (_, b)| s.wrapping_add(*b));
    // A tag of all zeros has checksum 0 but is nothing.
    sum == t[4] && t.iter().any(|&b| b != 0)
}

/// Tag location (sector or logical block in the partition space).
pub(super) fn tag_location(d: &[u8]) -> u32 {
    le32(d, 12)
}

/// CRC-ITU-T (polynomial 0x1021, initial value 0) as in ECMA-167 1/7.2.6.
pub(super) fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Checks the descriptor CRC over the `descCRCLength` bytes after the tag. `false` if the
/// range does not lie within the buffer.
pub(super) fn tag_crc_ok(d: &[u8]) -> bool {
    let len = le16(d, 10) as usize;
    match 16usize.checked_add(len).and_then(|e| d.get(16..e)) {
        Some(body) => crc16(body) == le16(d, 8),
        None => false,
    }
}

/// Complete tag check: identifier, checksum, location and optionally the CRC.
pub(super) fn tag_ok(d: &[u8], ids: &[u16], loc: u32, strict: bool) -> bool {
    ids.contains(&tag_id(d))
        && tag_checksum_ok(d)
        && tag_location(d) == loc
        && (!strict || tag_crc_ok(d))
}

/// Timestamp (ECMA-167 1/7.3) to Unix seconds; `None` for an empty or implausible value.
pub(super) fn timestamp(b: &[u8], off: usize) -> Option<i64> {
    let t = sub(b, off, 12);
    if t.len() < 12 {
        return None;
    }
    let tt = le16(t, 0);
    let typ = tt >> 12;
    // 12-bit two's complement, -2047 = time zone unknown.
    let tz = ((tt & 0x0FFF) as i16) << 4 >> 4;
    let year = le16(t, 2) as i16 as i64;
    let (mo, d, h, mi, s) = (t[4], t[5], t[6], t[7], t[8]);
    if year == 0 && mo == 0 {
        return None;
    }
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let local = days_from_civil(year, mo as i64, d as i64) * 86_400
        + h as i64 * 3600
        + mi as i64 * 60
        + s as i64;
    if typ == 1 && tz != -2047 && (-1440..=1440).contains(&tz) {
        Some(local - tz as i64 * 60)
    } else {
        Some(local)
    }
}

/// Whether the timestamp is local time of an unspecified zone (type 1, offset -2047).
pub(super) fn zone_unknown(b: &[u8], off: usize) -> bool {
    le16(b, off) == (1 << 12) | (-2047i16 as u16 & 0x0FFF)
}

/// OSTA CS0 string (compressed Unicode, UDF 2.1.1): first byte 8/254 = 8 bits per
/// character (Latin-1), 16/255 = UTF-16BE. From UDF 2.50, 254/255 mark names of deleted
/// entries and are read like 8/16.
pub(super) fn cs0(b: &[u8]) -> Option<String> {
    let (&id, rest) = b.split_first()?;
    match id {
        8 | 254 => Some(rest.iter().map(|&c| c as char).collect()),
        16 | 255 => Some(super::super::util::utf16be(rest)),
        _ => None,
    }
}

/// File name from the image: `/`, `\` and NUL become `_` (UDF does not forbid them everywhere).
pub(super) fn file_name(b: &[u8]) -> Option<String> {
    let n = cs0(b)?;
    Some(n.replace(['/', '\\', '\0'], "_"))
}

/// Logical address: partition reference (index of the partition map) and block number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Lba {
    pub part: u16,
    pub lbn: u32,
}

/// long_ad (ECMA-167 4/14.14.2): (length incl. type bits, address).
pub(super) fn long_ad(b: &[u8], off: usize) -> (u32, Lba) {
    (
        le32(b, off),
        Lba {
            lbn: le32(b, off + 4),
            part: le16(b, off + 8),
        },
    )
}

/// Size of an allocation descriptor per type (ICB flags bits 0–2).
pub(super) fn ad_size(ad_type: u16) -> Option<usize> {
    match ad_type {
        0 => Some(8),
        1 => Some(16),
        2 => Some(20),
        _ => None,
    }
}

/// Reads an allocation descriptor: (length incl. type bits, address). Short ADs lie in the
/// partition of the ICB (`own`).
pub(super) fn read_ad(b: &[u8], off: usize, ad_type: u16, own: u16) -> (u32, Lba) {
    match ad_type {
        0 => (
            le32(b, off),
            Lba {
                lbn: le32(b, off + 4),
                part: own,
            },
        ),
        1 => long_ad(b, off),
        _ => (
            le32(b, off),
            Lba {
                lbn: le32(b, off + 12),
                part: le16(b, off + 16),
            },
        ),
    }
}

/// Recognises a UDF volume recognition sequence entry `NSR02`/`NSR03` from 32 KiB.
pub(super) fn scan_vrs(head: &[u8]) -> bool {
    for step in [2048usize, 4096] {
        let mut off = 32_768usize;
        // at most 64 descriptors; the sequence ends at the first unknown entry
        for _ in 0..64 {
            let Some(id) = head.get(off + 1..off + 6) else {
                break;
            };
            match id {
                b"NSR02" | b"NSR03" => return true,
                b"CD001" | b"BEA01" | b"TEA01" | b"CDW02" | b"BOOT2" => {}
                _ => break,
            }
            if u8_at(head, off + 6) != 1 && id != b"CD001" {
                break;
            }
            off += step;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_spec_example() {
        // ECMA-167 1/7.2.6: the CRC of 0x70 0x6A 0x77 is 0x3299.
        assert_eq!(crc16(&[0x70, 0x6A, 0x77]), 0x3299);
    }

    #[test]
    fn timestamps() {
        // 2021-03-04 07:06:06 local, time zone +120 minutes (type 1) = 05:06:06 UTC
        let mut t = [0u8; 12];
        t[..2].copy_from_slice(&((1u16 << 12) | 120).to_le_bytes());
        t[2..4].copy_from_slice(&2021u16.to_le_bytes());
        t[4..9].copy_from_slice(&[3, 4, 7, 6, 6]);
        assert_eq!(timestamp(&t, 0), Some(1_614_834_366));
        // negative time zone (-60) and time zone unknown (-2047)
        t[..2].copy_from_slice(&((1u16 << 12) | (-60i16 as u16 & 0xFFF)).to_le_bytes());
        assert_eq!(timestamp(&t, 0), Some(1_614_834_366 + 7200 + 3600));
        assert!(!zone_unknown(&t, 0));
        t[..2].copy_from_slice(&((1u16 << 12) | (-2047i16 as u16 & 0xFFF)).to_le_bytes());
        assert!(zone_unknown(&t, 0));
        assert_eq!(timestamp(&t, 0), Some(1_614_834_366 + 7200));
        assert_eq!(timestamp(&[0u8; 12], 0), None);
        assert_eq!(timestamp(&[0xFF; 12], 0), None);
        assert_eq!(timestamp(&[0u8; 5], 0), None);
    }

    #[test]
    fn names() {
        assert_eq!(cs0(b"\x08abc").as_deref(), Some("abc"));
        assert_eq!(cs0(b"\x10\x00a\x6e\x87").as_deref(), Some("a\u{6e87}"));
        assert_eq!(cs0(b"\x10\x00a\x00").as_deref(), Some("a"));
        assert_eq!(cs0(b"\x07abc"), None);
        assert_eq!(cs0(b""), None);
        assert_eq!(file_name(b"\x08a/b").as_deref(), Some("a_b"));
    }

    #[test]
    fn tags() {
        let mut d = vec![0u8; 32];
        d[0] = 2;
        d[12] = 7;
        d[10] = 16;
        let c = crc16(&d[16..32]);
        d[8..10].copy_from_slice(&c.to_le_bytes());
        d[4] = d[..16]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .fold(0u8, |s, (_, b)| s.wrapping_add(*b));
        assert!(tag_ok(&d, &[TAG_AVDP], 7, true));
        assert!(!tag_ok(&d, &[TAG_AVDP], 8, true));
        d[20] = 1;
        assert!(tag_ok(&d, &[TAG_AVDP], 7, false));
        assert!(!tag_ok(&d, &[TAG_AVDP], 7, true));
        assert!(!tag_checksum_ok(&[0u8; 16]));
        assert!(!tag_checksum_ok(&[1u8; 3]));
    }

    #[test]
    fn vrs() {
        let mut h = vec![0u8; 64 * 1024];
        for (i, id) in [&b"BEA01"[..], b"NSR03", b"TEA01"].iter().enumerate() {
            let o = 32_768 + i * 2048;
            h[o + 1..o + 6].copy_from_slice(id);
            h[o + 6] = 1;
        }
        assert!(scan_vrs(&h));
        assert!(!scan_vrs(&h[..32_770]));
        assert!(!scan_vrs(&[]));
    }
}
