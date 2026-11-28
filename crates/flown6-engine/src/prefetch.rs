//! Windows prefetch (`.pf`, SCCA), ADR 0039. Own implementation based on the public
//! format description (libyal "Windows Prefetch File (PF) format").
//!
//! From Windows 10 on the files are compressed: header `MAM` + method (0x04 XPRESS Huffman; if
//! bit 7 is set, a CRC32 follows), `u32` size, then the data in 64 KiB blocks. Inside
//! (as in older versions, uncompressed) `SCCA` with version (17 XP, 23 Vista/7, 26 8.x,
//! 30/31 10/11), name of the executed file (UTF-16, 60 bytes from 0x10), path hash (0x4C),
//! section with file names (offset 0x64, size 0x68), volumes (0x6C, count 0x70) and
//! last run times (one up to 17/23, eight from 26) plus counter.

use crate::bytes::{le32, le64};
const MAX_PF: usize = 64 << 20;

/// Is this a prefetch file (compressed or not)?
pub fn is_prefetch(head: &[u8]) -> bool {
    head.get(4..8) == Some(b"SCCA")
        || (head.starts_with(b"MAM") && head.get(3).is_some_and(|f| f & 0x0F == 4))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Volume {
    pub device_path: String,
    pub serial: String,
    /// Creation time of the volume (FILETIME).
    pub created: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Prefetch {
    pub version: u32,
    pub executable: String,
    pub hash: String,
    pub run_count: u32,
    /// Run times (FILETIME), newest first, without empty ones.
    pub run_times: Vec<u64>,
    /// Files loaded by the program (NT paths like `\VOLUME{…}\WINDOWS\SYSTEM32\…`).
    pub files: Vec<String>,
    pub volumes: Vec<Volume>,
}

/// Decompresses a MAM-compressed file; uncompressed ones come back unchanged.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.starts_with(b"MAM") {
        return Ok(data.to_vec());
    }
    let flags = *data.get(3).ok_or("MAM header too short")?;
    if flags & 0x0F != 4 {
        return Err(format!("MAM method {flags:#x} not supported"));
    }
    let size = le32(data, 4).ok_or("MAM header too short")? as usize;
    if size > MAX_PF {
        return Err("MAM: implausible size".into());
    }
    let start = if flags & 0x80 != 0 { 12 } else { 8 };
    flown6_image::fs::mscomp::xpress_huffman(data.get(start..).ok_or("MAM: no data")?, size)
        .map_err(|e| e.to_string())
}

/// Reads a prefetch file.
pub fn parse(data: &[u8]) -> Result<Prefetch, String> {
    let d = decompress(data)?;
    if d.get(4..8) != Some(b"SCCA") {
        return Err("no SCCA signature".into());
    }
    let version = le32(&d, 0).unwrap_or(0);
    let executable = crate::bytes::utf16le_z(d.get(0x10..0x4C).unwrap_or(&[]));
    let hash = format!("{:08X}", le32(&d, 0x4C).unwrap_or(0));
    let files_off = le32(&d, 0x64).unwrap_or(0) as usize;
    let files_size = le32(&d, 0x68).unwrap_or(0) as usize;
    let vol_off = le32(&d, 0x6C).unwrap_or(0) as usize;
    let vol_count = le32(&d, 0x70).unwrap_or(0) as usize;
    let (times, run_count) = match version {
        17 => (
            vec![le64(&d, 0x78).unwrap_or(0)],
            le32(&d, 0x90).unwrap_or(0),
        ),
        23 => (
            vec![le64(&d, 0x80).unwrap_or(0)],
            le32(&d, 0x98).unwrap_or(0),
        ),
        26 | 30 | 31 => {
            let t: Vec<u64> = (0..8)
                .map(|i| le64(&d, 0x80 + 8 * i).unwrap_or(0))
                .collect();
            // Version 30/31 exists with two header lengths: metrics table at 0x130 (counter at
            // 0xD0, like version 26) or at 0x128 (counter at 0xC8).
            let metrics = le32(&d, 0x54).unwrap_or(0);
            let at = if version >= 30 && metrics == 0x128 {
                0xC8
            } else {
                0xD0
            };
            (t, le32(&d, at).unwrap_or(0))
        }
        v => return Err(format!("prefetch version {v} unknown")),
    };
    let run_times = times.into_iter().filter(|&t| t != 0).collect();
    let files = d
        .get(files_off..files_off.saturating_add(files_size))
        .map(|b| {
            crate::bytes::utf16le(b)
                .split('\0')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    // Volume entries: 40 bytes (version 17) or 104 (from 23); path relative to the volume section.
    let entry = if version == 17 { 40 } else { 104 };
    let mut volumes = Vec::new();
    for i in 0..vol_count.min(64) {
        let e = vol_off + entry * i;
        let (Some(p_off), Some(p_len), Some(created), Some(serial)) = (
            le32(&d, e),
            le32(&d, e + 4),
            le64(&d, e + 8),
            le32(&d, e + 16),
        ) else {
            break;
        };
        let p = vol_off + p_off as usize;
        let device_path = d
            .get(p..p + 2 * p_len as usize)
            .map(crate::bytes::utf16le_z)
            .unwrap_or_default();
        volumes.push(Volume {
            device_path,
            serial: format!("{serial:08X}"),
            created,
        });
    }
    Ok(Prefetch {
        version,
        executable,
        hash,
        run_count,
        run_times,
        files,
        volumes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncompressed_v30() {
        let mut d = vec![0u8; 0x200];
        d[0..4].copy_from_slice(&30u32.to_le_bytes());
        d[4..8].copy_from_slice(b"SCCA");
        for (i, u) in "LANTERN.EXE".encode_utf16().enumerate() {
            d[0x10 + 2 * i..0x12 + 2 * i].copy_from_slice(&u.to_le_bytes());
        }
        d[0x4C..0x50].copy_from_slice(&0x1234_ABCDu32.to_le_bytes());
        d[0x54..0x58].copy_from_slice(&0x130u32.to_le_bytes());
        d[0x80..0x88].copy_from_slice(&134_368_713_300_000_000u64.to_le_bytes());
        d[0xD0..0xD4].copy_from_slice(&5u32.to_le_bytes());
        let mut names = Vec::new();
        for u in "\\VOLUME{X}\\A.DLL\0\\VOLUME{X}\\LANTERN.EXE\0".encode_utf16() {
            names.extend(u.to_le_bytes());
        }
        d[0x100..0x100 + names.len()].copy_from_slice(&names);
        d[0x64..0x68].copy_from_slice(&0x100u32.to_le_bytes());
        d[0x68..0x6C].copy_from_slice(&(names.len() as u32).to_le_bytes());
        let p = parse(&d).unwrap_or_default();
        assert_eq!(p.executable, "LANTERN.EXE");
        assert_eq!(p.hash, "1234ABCD");
        assert_eq!(p.run_count, 5);
        assert_eq!(p.run_times, vec![134_368_713_300_000_000]);
        assert_eq!(p.files.len(), 2);
    }

    #[test]
    fn truncated_mam_header() {
        for n in 0..12 {
            let d = &b"MAM\x04\xff\xff\xff\x7f\0\0\0\0"[..n];
            let _ = parse(d);
            let _ = decompress(d);
        }
    }
}
