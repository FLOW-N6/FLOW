//! ShimCache / AppCompatCache (ADR 0044): evidence of execution or presence for programs.
//!
//! In the SYSTEM hive under `…\Control\Session Manager\AppCompatCache` Windows keeps the value
//! `AppCompatCache`: a list of recently seen executable files with their path and the
//! last modification time (`$STANDARD_INFORMATION`) at the time of the entry. The order is
//! MRU-like (newest first). The entry does not necessarily prove execution, but the
//! presence of the file – a central artifact because it also names deleted programs.
//!
//! Supported formats: Windows 10/11 (`10ts` entries), Windows 8/8.1 (`00ts`/`10ts`, 128-byte
//! header, package name and flags between path and time) and Windows 7 (header magic `0xBADC0FEE`). Own implementation based on publicly
//! documented format descriptions.

use crate::bytes::{le16, le32, le64};
/// An entry of the AppCompatCache.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Path of the executable file (as in the cache, often with a `\??\` prefix).
    pub path: String,
    /// Last modification of the file (FILETIME, 0 = unknown).
    pub last_modified: u64,
    /// Position in the cache (0 = newest entry).
    pub position: u32,
    /// Windows 7/8: whether the entry is marked as "executed" (otherwise `None`).
    pub executed: Option<bool>,
}

fn utf16(b: &[u8]) -> String {
    crate::bytes::utf16le(b).trim_end_matches('\0').to_string()
}

/// Parse an AppCompatCache blob. Chooses the format by header.
pub fn parse(data: &[u8]) -> Vec<Entry> {
    parse_noted(data).0
}

/// Like [`parse`]; also says what of the blob could not be read.
pub fn parse_noted(data: &[u8]) -> (Vec<Entry>, Option<String>) {
    let (entries, end) = parse_all(data);
    let sig = le32(data, 0).unwrap_or(0);
    let note = if entries.is_empty() && !matches!(sig, 0xBADC0FEE | 0x80 | 0x34 | 0x30) {
        (!data.is_empty()).then(|| format!("unknown format (header 0x{sig:08X}), not read"))
    } else {
        // Padding of zeros at the end is no entry.
        data.get(end..)
            .is_some_and(|r| r.len() >= 12 && r.iter().any(|&b| b != 0))
            .then(|| {
                format!(
                    "damaged after {} entries, the rest was not read",
                    entries.len()
                )
            })
    };
    (entries, note)
}

/// The entries and where reading them ended (Windows 7, with its table of entries and separate
/// data area: the end of the data if all entries were read).
fn parse_all(data: &[u8]) -> (Vec<Entry>, usize) {
    if data.len() < 4 {
        return (Vec::new(), 0);
    }
    let sig = le32(data, 0).unwrap_or(0);
    match sig {
        0xBADC0FEE => parse_win7(data),
        0x80 => parse_entries(data, 0x80, true), // Windows 8/8.1
        0x34 => parse_entries(data, 0x34, false), // Windows 10/11
        0x30 => parse_entries(data, 0x30, false), // Windows 10 TH1/TH2
        _ => {
            // Unknown header: still search for the first `10ts`/`00ts` entry.
            find_sig_and_parse(data)
        }
    }
}

fn find_sig_and_parse(data: &[u8]) -> (Vec<Entry>, usize) {
    for i in 0..data.len().saturating_sub(4) {
        let s = &data[i..i + 4];
        if s == b"10ts" || s == b"00ts" {
            return parse_entries(data, i, true);
        }
    }
    (Vec::new(), 0)
}

/// What follows the path in a Windows 8/8.1 entry: u16 length and package name, insertion flags,
/// shim flags, FILETIME, u32 length and data. `(FILETIME, executed)`, only if these lengths add
/// up exactly to the entry.
fn win8_tail(tail: &[u8]) -> Option<(u64, bool)> {
    let at = 2 + usize::from(le16(tail, 0)?);
    let flags = le32(tail, at)?;
    let ft = le64(tail, at + 8)?;
    let len = le32(tail, at + 16)? as usize;
    // Insertion flag 0x2: the program was executed (as in Windows 7).
    (at + 20 + len == tail.len()).then_some((ft, flags & 0x2 != 0))
}

/// Read entries in 10ts/00ts format from `start`; also returns where they end. `win8`: the
/// entries may have the layout of Windows 8/8.1; one whose lengths do not fit it is read as
/// Windows 10.
fn parse_entries(data: &[u8], start: usize, win8: bool) -> (Vec<Entry>, usize) {
    let mut out = Vec::new();
    let mut p = start;
    let mut pos = 0u32;
    while p + 12 <= data.len() {
        let sig = &data[p..p + 4];
        if sig != b"10ts" && sig != b"00ts" {
            break;
        }
        // 0x00 magic(4) 0x04 unknown(4) 0x08 ce_data_size(4) 0x0C path_size(2) 0x0E path …
        let ce_size = match le32(data, p + 8) {
            Some(v) => v as usize,
            None => break,
        };
        let entry_end = p + 12 + ce_size;
        if entry_end > data.len() || ce_size < 10 {
            break;
        }
        let path_size = le16(data, p + 12).unwrap_or(0) as usize;
        let pstart = p + 14;
        // The path lies inside the entry; a damaged size must not read into the next one.
        if pstart + path_size > entry_end {
            break;
        }
        let path = utf16(&data[pstart..pstart + path_size]);
        let tail = &data[pstart + path_size..entry_end];
        let (last_modified, executed) = match win8.then(|| win8_tail(tail)).flatten() {
            Some((ft, executed)) => (ft, Some(executed)),
            // Windows 10: after the path 8 bytes FILETIME.
            None => (le64(data, pstart + path_size).unwrap_or(0), None),
        };
        out.push(Entry {
            path,
            last_modified,
            position: pos,
            executed,
        });
        pos += 1;
        p = entry_end;
    }
    (out, p)
}

/// Windows 7 (header magic 0xBADC0FEE). 32- or 64-bit entries, paths in the data area at the offset.
fn parse_win7(data: &[u8]) -> (Vec<Entry>, usize) {
    let num = le32(data, 4).unwrap_or(0) as usize;
    // Heuristic 32/64-bit: in the 64-bit layout bytes 8–11 of the first entry are padding (0).
    let header = 128usize;
    if data.len() < header + 16 {
        return (Vec::new(), data.len());
    }
    let is64 = le32(data, header + 4).map(|v| v == 0).unwrap_or(false)
        && le16(data, header).unwrap_or(0) != 0;
    let ent_size = if is64 { 48 } else { 32 };
    let mut out = Vec::new();
    let mut end = data.len();
    for i in 0..num {
        let e = header + i * ent_size;
        if e + ent_size > data.len() {
            // More entries announced than there are.
            end = header;
            break;
        }
        let path_len = le16(data, e).unwrap_or(0) as usize;
        let (path_off, ft) = if is64 {
            (
                le64(data, e + 8).unwrap_or(0) as usize,
                le64(data, e + 16).unwrap_or(0),
            )
        } else {
            (
                le32(data, e + 4).unwrap_or(0) as usize,
                le64(data, e + 8).unwrap_or(0),
            )
        };
        let path = path_off
            .checked_add(path_len)
            .and_then(|end| data.get(path_off..end))
            .map(utf16)
            .unwrap_or_default();
        // Flag "executed": lowest bit of the InsertFlags field.
        let flags_off = if is64 { e + 24 } else { e + 16 };
        let executed = le32(data, flags_off).map(|f| f & 0x2 != 0);
        out.push(Entry {
            path,
            last_modified: ft,
            position: i as u32,
            executed,
        });
    }
    (out, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ft(iso_year: u64) -> u64 {
        // roughly: any FILETIME not equal to 0
        iso_year
    }

    #[test]
    fn win10_entries() {
        // Two 10ts entries with path and FILETIME, header 0x34 bytes.
        let mut d = vec![0u8; 0x34];
        d[0] = 0x34;
        for (path, t) in [
            ("\\??\\C:\\dcode.exe", 0x01D3_u64),
            ("\\??\\C:\\setmace.exe", 0x01D4),
        ] {
            let p: Vec<u8> = path.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
            let ce_size = 2 + p.len() + 8 + 4; // path_size + path + filetime + data_size
            d.extend_from_slice(b"10ts");
            d.extend_from_slice(&[0, 0, 0, 0]);
            d.extend_from_slice(&(ce_size as u32).to_le_bytes());
            d.extend_from_slice(&(p.len() as u16).to_le_bytes());
            d.extend_from_slice(&p);
            d.extend_from_slice(&ft(t).to_le_bytes());
            d.extend_from_slice(&[0, 0, 0, 0]);
        }
        let e = parse(&d);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].path, "\\??\\C:\\dcode.exe");
        assert_eq!(e[0].last_modified, 0x01D3);
        assert_eq!(e[1].path, "\\??\\C:\\setmace.exe");
        assert_eq!(e[1].position, 1);
    }
    /// A Windows 8.1 entry: package name, flags and data around the time.
    fn win8_entry(path: &str, package: &[u8], flags: u32, t: u64, data: &[u8]) -> Vec<u8> {
        let p: Vec<u8> = path.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let mut e = (p.len() as u16).to_le_bytes().to_vec();
        e.extend_from_slice(&p);
        e.extend_from_slice(&(package.len() as u16).to_le_bytes());
        e.extend_from_slice(package);
        e.extend_from_slice(&flags.to_le_bytes());
        e.extend_from_slice(&0u32.to_le_bytes());
        e.extend_from_slice(&t.to_le_bytes());
        e.extend_from_slice(&(data.len() as u32).to_le_bytes());
        e.extend_from_slice(data);
        let mut d = b"10ts\0\0\0\0".to_vec();
        d.extend_from_slice(&(e.len() as u32).to_le_bytes());
        d.extend_from_slice(&e);
        d
    }

    #[test]
    fn win8_entries_have_flags_and_package() {
        const T: u64 = 132_223_104_000_000_000;
        let mut d = vec![0u8; 0x80];
        d[0] = 0x80;
        d.extend(win8_entry("C:\\a.exe", b"", 2, T, &[1, 2, 3, 4]));
        d.extend(win8_entry("C:\\b.exe", b"p\0k\0", 0, T + 1, b""));
        let (e, note) = parse_noted(&d);
        assert_eq!(note, None);
        assert_eq!(e.len(), 2);
        assert_eq!((e[0].last_modified, e[0].executed), (T, Some(true)));
        assert_eq!(e[1].path, "C:\\b.exe");
        assert_eq!((e[1].last_modified, e[1].executed), (T + 1, Some(false)));
        // A damaged third entry ends the reading, but not silently.
        d.extend_from_slice(b"XXts\x01\x01\x01\x01\x01\x01\x01\x01");
        let (e, note) = parse_noted(&d);
        assert_eq!(e.len(), 2);
        assert!(note.is_some_and(|n| n.contains("after 2 entries")));
    }

    #[test]
    fn unknown_header_is_named() {
        let mut d = vec![0u8; 400];
        d[..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        let (e, note) = parse_noted(&d);
        assert!(e.is_empty());
        assert!(note.is_some_and(|n| n.contains("0xDEADBEEF")));
        // An empty cache is no error.
        let mut d = vec![0u8; 0x34];
        d[0] = 0x34;
        assert_eq!(parse_noted(&d), (Vec::new(), None));
    }
}
