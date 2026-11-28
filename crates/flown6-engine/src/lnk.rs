//! Windows shortcuts (`.lnk`, Shell Link) and jump lists, ADR 0039. Own implementation
//! based on the open specifications [MS-SHLLINK] and [MS-CFB].
//!
//! Shell Link: 76-byte header (flags, attributes, three FILETIMEs and size of the target), optional
//! ItemID list (skipped), LinkInfo (volume: drive type, serial number, label; local
//! base path or network share; path suffix), strings (description, relative path,
//! working directory, arguments, icon) and extra blocks (tracker: NetBIOS name of the machine).
//!
//! Jump lists (`*.automaticDestinations-ms`) are compound files; every numbered stream is a
//! Shell Link, the stream `DestList` gives access time and count per entry.

use crate::bytes::{le16, le32, le64, utf16le as utf16};
/// NUL-terminated string from `o` (8 bit, read as Windows-1252/Latin-1).
fn cstr(b: &[u8], o: usize) -> Option<String> {
    let s = b.get(o..)?;
    let end = s.iter().position(|&c| c == 0)?;
    Some(s[..end].iter().map(|&c| char::from(c)).collect())
}

/// NUL-terminated UTF-16 string from `o`.
fn wstr(b: &[u8], o: usize) -> Option<String> {
    let s = b.get(o..)?;
    let end = s.as_chunks::<2>().0.iter().position(|c| *c == [0, 0])?;
    Some(utf16(&s[..2 * end]))
}

pub const CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// Is this a Shell Link?
pub fn is_lnk(head: &[u8]) -> bool {
    le32(head, 0) == Some(0x4C) && head.get(4..20) == Some(&CLSID)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lnk {
    pub flags: u32,
    pub attributes: u32,
    pub target_created: u64,
    pub target_accessed: u64,
    pub target_modified: u64,
    pub target_size: u32,
    /// Target: local path or `\\server\share\…`.
    pub target_path: Option<String>,
    pub drive_type: Option<u32>,
    pub volume_serial: Option<String>,
    pub volume_label: Option<String>,
    pub network_share: Option<String>,
    pub description: Option<String>,
    pub relative_path: Option<String>,
    pub working_dir: Option<String>,
    pub arguments: Option<String>,
    pub icon: Option<String>,
    /// NetBIOS name of the machine on which the target lay (tracker block).
    pub machine_id: Option<String>,
}

/// Reads a Shell Link.
pub fn parse(b: &[u8]) -> Result<Lnk, String> {
    if !is_lnk(b) {
        return Err("not a Shell Link".into());
    }
    let mut l = Lnk {
        flags: le32(b, 20).unwrap_or(0),
        attributes: le32(b, 24).unwrap_or(0),
        target_created: le64(b, 28).unwrap_or(0),
        target_accessed: le64(b, 36).unwrap_or(0),
        target_modified: le64(b, 44).unwrap_or(0),
        target_size: le32(b, 52).unwrap_or(0),
        ..Default::default()
    };
    let f = l.flags;
    let unicode = f & 0x80 != 0;
    let mut p = 76usize;
    if f & 0x01 != 0 {
        p += 2 + usize::from(le16(b, p).ok_or("ItemID list truncated")?);
    }
    if f & 0x02 != 0 {
        let li = p;
        let size = le32(b, li).ok_or("LinkInfo truncated")? as usize;
        let hsize = le32(b, li + 4).unwrap_or(0) as usize;
        let lflags = le32(b, li + 8).unwrap_or(0);
        let vol = le32(b, li + 12).unwrap_or(0) as usize;
        let base = le32(b, li + 16).unwrap_or(0) as usize;
        let net = le32(b, li + 20).unwrap_or(0) as usize;
        let suffix = le32(b, li + 24).unwrap_or(0) as usize;
        let (base_u, suffix_u) = if hsize >= 0x24 {
            (
                le32(b, li + 28).unwrap_or(0) as usize,
                le32(b, li + 32).unwrap_or(0) as usize,
            )
        } else {
            (0, 0)
        };
        let suf = if suffix_u > 0 {
            wstr(b, li + suffix_u)
        } else if suffix > 0 {
            cstr(b, li + suffix)
        } else {
            None
        }
        .unwrap_or_default();
        if lflags & 1 != 0 && vol > 0 {
            let v = li + vol;
            l.drive_type = le32(b, v + 4);
            l.volume_serial = le32(b, v + 8).map(|s| format!("{:04X}-{:04X}", s >> 16, s & 0xFFFF));
            let lo = le32(b, v + 12).unwrap_or(0) as usize;
            l.volume_label = if lo == 0x14 {
                le32(b, v + 16).and_then(|o| wstr(b, v + o as usize))
            } else {
                cstr(b, v + lo)
            }
            .filter(|s| !s.is_empty());
            let basep = if base_u > 0 {
                wstr(b, li + base_u)
            } else {
                cstr(b, li + base)
            };
            if let Some(bp) = basep {
                l.target_path = Some(format!("{bp}{suf}"));
            }
        }
        if lflags & 2 != 0 && net > 0 {
            let n = li + net;
            let name_off = le32(b, n + 8).unwrap_or(0) as usize;
            let share = if name_off > 0x14 {
                le32(b, n + 20).and_then(|o| wstr(b, n + o as usize))
            } else {
                cstr(b, n + name_off)
            };
            if let Some(s) = share {
                if l.target_path.is_none() {
                    l.target_path = Some(if suf.is_empty() {
                        s.clone()
                    } else {
                        format!("{}\\{suf}", s.trim_end_matches('\\'))
                    });
                }
                l.network_share = Some(s);
            }
        }
        p = li + size;
    }
    let mut strings: [Option<String>; 5] = Default::default();
    for (i, bit) in [0x04u32, 0x08, 0x10, 0x20, 0x40].iter().enumerate() {
        if f & bit == 0 {
            continue;
        }
        let n = usize::from(le16(b, p).ok_or("strings truncated")?);
        p += 2;
        let len = if unicode { 2 * n } else { n };
        let s = b.get(p..p + len).ok_or("string truncated")?;
        strings[i] = Some(if unicode {
            utf16(s)
        } else {
            s.iter().map(|&c| char::from(c)).collect()
        });
        p += len;
    }
    let [description, relative_path, working_dir, arguments, icon] = strings;
    l.description = description;
    l.relative_path = relative_path;
    l.working_dir = working_dir;
    l.arguments = arguments;
    l.icon = icon;
    // Extra blocks
    for _ in 0..64 {
        let Some(size) = le32(b, p) else { break };
        let size = size as usize;
        if size < 8 {
            break;
        }
        if le32(b, p + 4) == Some(0xA000_0003) {
            l.machine_id = cstr(b, p + 16).filter(|s| !s.is_empty());
        }
        p += size;
    }
    Ok(l)
}

// ---------------------------------------------------------------------------------------------
// Compound File (MS-CFB), only as much as needed for jump lists.

const ENDOFCHAIN: u32 = 0xFFFF_FFFE;

/// A stream of a compound file: name and content.
pub struct Stream {
    pub name: String,
    pub data: Vec<u8>,
}

/// Reads all streams (not storages) of a compound file.
pub fn cfb_streams(b: &[u8]) -> Result<Vec<Stream>, String> {
    if b.get(..8) != Some(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return Err("not a compound file".into());
    }
    // Sector sizes from the data: 128 B .. 64 KiB (smaller gives underflows, larger is garbage).
    let ss = 1usize << le16(b, 30).unwrap_or(9).clamp(7, 16);
    let mss = 1usize << le16(b, 32).unwrap_or(6).clamp(2, 16);
    // More FAT entries than sectors in the file are garbage (DIFAT references to the same sector).
    let max_fat = b.len() / ss + ss / 4;
    let n_fat = le32(b, 44).unwrap_or(0) as usize;
    let dir_start = le32(b, 48).unwrap_or(ENDOFCHAIN);
    let cutoff = le32(b, 56).unwrap_or(4096) as usize;
    let minifat_start = le32(b, 60).unwrap_or(ENDOFCHAIN);
    let mut difat: Vec<u32> = (0..109).filter_map(|i| le32(b, 76 + 4 * i)).collect();
    let mut next = le32(b, 68).unwrap_or(ENDOFCHAIN);
    let sector = |n: u32| -> Option<&[u8]> {
        let o = (n as usize + 1).checked_mul(ss)?;
        b.get(o..o + ss)
    };
    for _ in 0..1024 {
        if next >= ENDOFCHAIN - 1 {
            break;
        }
        let Some(s) = sector(next) else { break };
        difat.extend((0..ss / 4 - 1).filter_map(|i| le32(s, 4 * i)));
        next = le32(s, ss - 4).unwrap_or(ENDOFCHAIN);
    }
    let mut fat = Vec::new();
    for &d in difat.iter().take(n_fat) {
        if fat.len() >= max_fat {
            break;
        }
        if let Some(s) = sector(d) {
            fat.extend((0..ss / 4).filter_map(|i| le32(s, 4 * i)));
        }
    }
    // Chain from `start`, at most `limit` bytes (cycles in the FAT would otherwise run up to fat.len()).
    let chain = |start: u32, limit: usize| -> Vec<u8> {
        let mut out = Vec::new();
        let mut cur = start;
        for _ in 0..fat.len().max(1) {
            if cur >= ENDOFCHAIN - 1 || out.len() >= limit {
                break;
            }
            match sector(cur) {
                Some(s) => out.extend_from_slice(s),
                None => break,
            }
            cur = fat.get(cur as usize).copied().unwrap_or(ENDOFCHAIN);
        }
        out
    };
    let dir = chain(dir_start, b.len());
    let minifat_raw = chain(minifat_start, b.len());
    let minifat: Vec<u32> = (0..minifat_raw.len() / 4)
        .filter_map(|i| le32(&minifat_raw, 4 * i))
        .collect();
    let entries: Vec<&[u8]> = dir.as_chunks::<128>().0.iter().map(|e| &e[..]).collect();
    let root_stream = entries
        .first()
        .map(|e| chain(le32(e, 116).unwrap_or(ENDOFCHAIN), b.len()))
        .unwrap_or_default();
    let mut out = Vec::new();
    // All streams together: at most a multiple of the file (streams pointing to the same sectors
    // would otherwise amplify quadratically).
    let mut budget = b.len().saturating_mul(4).saturating_add(1 << 20);
    for e in entries.iter().skip(1) {
        if budget == 0 {
            break;
        }
        if e[66] != 2 {
            continue; // streams only
        }
        let nlen = usize::from(le16(e, 64).unwrap_or(0)).min(64);
        let name = utf16(&e[..nlen.saturating_sub(2)]);
        let start = le32(e, 116).unwrap_or(ENDOFCHAIN);
        let size = (le64(e, 120).unwrap_or(0) as usize & 0xFFFF_FFFF).min(b.len());
        let data = if size < cutoff {
            let mut v = Vec::with_capacity(size.min(root_stream.len()));
            let mut cur = start;
            for _ in 0..minifat.len().max(1) {
                if cur >= ENDOFCHAIN - 1 || v.len() >= size {
                    break;
                }
                let o = cur as usize * mss;
                match root_stream.get(o..o + mss) {
                    Some(s) => v.extend_from_slice(s),
                    None => break,
                }
                cur = minifat.get(cur as usize).copied().unwrap_or(ENDOFCHAIN);
            }
            v.truncate(size);
            v
        } else {
            let mut v = chain(start, size);
            v.truncate(size);
            v
        };
        budget = budget.saturating_sub(data.len().max(1));
        out.push(Stream { name, data });
    }
    Ok(out)
}

/// Entry of the `DestList` stream of a jump list (version 3/4, Windows 10+; version 1 for 7/8).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DestEntry {
    /// Number of the associated stream (hexadecimal as name).
    pub entry: u32,
    pub hostname: String,
    pub last_access: u64,
    pub pinned: bool,
    pub access_count: u32,
    pub path: String,
}

/// Reads `DestList`.
pub fn destlist(b: &[u8]) -> Vec<DestEntry> {
    let version = le32(b, 0).unwrap_or(0);
    let count = le32(b, 4).unwrap_or(0) as usize;
    let mut out = Vec::new();
    let mut p = 32;
    for _ in 0..count.min(10_000) {
        // Checksum 8, volume/file droid 32, birth droids 32, NetBIOS 16 (72), entry 8 (88),
        // weight (f32) 4 (96), last access 8 (100), pinned 4 (108)
        let Some(entry) = le32(b, p + 88) else { break };
        let hostname = cstr(b.get(p + 72..p + 88).unwrap_or(&[]), 0).unwrap_or_default();
        let last_access = le64(b, p + 100).unwrap_or(0);
        let pinned = le32(b, p + 108).map(|x| x != 0xFFFF_FFFF).unwrap_or(false);
        // Version 3/4 (Windows 10+): access count at 116, path length at 128, 4 bytes after the
        // path; version 1 (Windows 7/8): path length at 112.
        let (len_at, extra) = if version >= 3 { (128, 4) } else { (112, 0) };
        let access_count = if version >= 3 {
            le32(b, p + 116).unwrap_or(0)
        } else {
            0
        };
        let Some(n) = le16(b, p + len_at) else { break };
        let n = usize::from(n);
        let path = b
            .get(p + len_at + 2..p + len_at + 2 + 2 * n)
            .map(utf16)
            .unwrap_or_default();
        out.push(DestEntry {
            entry,
            hostname,
            last_access,
            pinned,
            access_count,
            path,
        });
        p += len_at + 2 + 2 * n + extra;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shell Link with LinkInfo (local path), working directory and tracker block.
    pub(crate) fn sample() -> Vec<u8> {
        let mut b = vec![0u8; 76];
        b[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        b[4..20].copy_from_slice(&CLSID);
        b[20..24].copy_from_slice(&(0x02u32 | 0x10 | 0x80).to_le_bytes());
        b[28..36].copy_from_slice(&134_368_713_300_000_000u64.to_le_bytes());
        b[52..56].copy_from_slice(&4321u32.to_le_bytes());
        let base = b"C:\\Users\\q\\Documents\\tides.xlsx\0";
        let mut vol = Vec::new();
        vol.extend(17u32.to_le_bytes()); // size
        vol.extend(3u32.to_le_bytes()); // fest
        vol.extend(0x1A2B_3C4Du32.to_le_bytes());
        vol.extend(16u32.to_le_bytes());
        vol.push(0);
        let li_h = 28usize;
        let mut li = Vec::new();
        let total = li_h + vol.len() + base.len() + 1;
        li.extend((total as u32).to_le_bytes());
        li.extend((li_h as u32).to_le_bytes());
        li.extend(1u32.to_le_bytes());
        li.extend((li_h as u32).to_le_bytes());
        li.extend(((li_h + vol.len()) as u32).to_le_bytes());
        li.extend(0u32.to_le_bytes());
        li.extend(((total - 1) as u32).to_le_bytes());
        li.extend(&vol);
        li.extend(base);
        li.push(0);
        b.extend(li);
        let wd: Vec<u8> = "C:\\Users\\q"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        b.extend(((wd.len() / 2) as u16).to_le_bytes());
        b.extend(wd);
        let mut tr = vec![0u8; 96];
        tr[0..4].copy_from_slice(&96u32.to_le_bytes());
        tr[4..8].copy_from_slice(&0xA000_0003u32.to_le_bytes());
        tr[16..21].copy_from_slice(b"kite1");
        b.extend(tr);
        b.extend(0u32.to_le_bytes());
        b
    }

    #[test]
    fn shell_link() {
        let l = parse(&sample()).unwrap_or_default();
        assert_eq!(
            l.target_path.as_deref(),
            Some("C:\\Users\\q\\Documents\\tides.xlsx")
        );
        assert_eq!(l.volume_serial.as_deref(), Some("1A2B-3C4D"));
        assert_eq!(l.drive_type, Some(3));
        assert_eq!(l.working_dir.as_deref(), Some("C:\\Users\\q"));
        assert_eq!(l.machine_id.as_deref(), Some("kite1"));
        assert_eq!(l.target_size, 4321);
    }

    /// Compound file with sector size 1 (underflow), DIFAT pointing 109 times to the same sector,
    /// and streams that all read the same cyclic chain: no panic, bounded.
    #[test]
    fn hostile_compound_files() {
        let mut b = vec![0u8; 512 * 8];
        b[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        for shift in [0u16, 1, 2, 9, 40] {
            b[30..32].copy_from_slice(&shift.to_le_bytes());
            let _ = cfb_streams(&b);
        }
        b[30..32].copy_from_slice(&9u16.to_le_bytes());
        b[44..48].copy_from_slice(&u32::MAX.to_le_bytes());
        b[48..52].copy_from_slice(&1u32.to_le_bytes()); // Verzeichnis ab Sektor 1
        b[56..60].copy_from_slice(&0u32.to_le_bytes()); // everything via the FAT
        b[60..64].copy_from_slice(&ENDOFCHAIN.to_le_bytes());
        b[68..72].copy_from_slice(&ENDOFCHAIN.to_le_bytes());
        for i in 0..109 {
            b[76 + 4 * i..80 + 4 * i].copy_from_slice(&0u32.to_le_bytes());
        }
        // FAT (sector 0): sector 1 → 2 → 1 (cycle).
        let fat = 512;
        b[fat + 4..fat + 8].copy_from_slice(&2u32.to_le_bytes());
        b[fat + 8..fat + 12].copy_from_slice(&1u32.to_le_bytes());
        // Directory entries in sector 1/2: all streams, start 1, size 4 GiB - 1.
        for e in 0..8 {
            let o = 1024 + 128 * e;
            b[o + 66] = 2;
            b[o + 116..o + 120].copy_from_slice(&1u32.to_le_bytes());
            b[o + 120..o + 128].copy_from_slice(&0xFFFF_FFFFu64.to_le_bytes());
        }
        let s = cfb_streams(&b).expect("cfb");
        let total: usize = s.iter().map(|x| x.data.len()).sum();
        assert!(total <= b.len() * 5 + (1 << 20), "{total}");
        for m in crate::value::corrupt_variants(&b, 2000) {
            let _ = cfb_streams(&m);
        }
        for m in crate::value::corrupt_variants(&sample(), 2000) {
            let _ = parse(&m);
        }
    }
}
