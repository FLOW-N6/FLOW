//! Document containers: ZIP including office formats, OLE2.

use super::marks::{Mark, MarkView};
use super::{Outcome, Src};

/// ZIP: end-of-central-directory whose offsets add up relative to the header. The locations
/// of the EOCD signature come from the shared index [`MarkView`], so that consecutive
/// candidates (and other threads) do not read the same range several times.
pub(super) fn zip(s: &mut Src<'_>, marks: &mut MarkView<'_>) -> (Outcome, &'static str) {
    const MAX: u64 = 4 << 30;
    // EOCD candidates checked by reading, per header (most are already ruled out arithmetically):
    // many foreign signatures (embedded ZIPs, garbage) should not cause quadratic
    // effort.
    const MAX_TRIES: usize = 1024;
    let (Some(method), Some(name_len)) = (s.le16(8), s.le16(26)) else {
        return (Outcome::No, "zip");
    };
    if !matches!(method, 0 | 8 | 9 | 12 | 14 | 93 | 95 | 98 | 99) || name_len == 0 {
        return (Outcome::No, "zip");
    }
    let base = s.base;
    let until = base + s.limit.min(MAX);
    let dev = s.dev;
    let mut tries = 0;
    let mut out = (Outcome::Open, "zip");
    marks.each(dev, base + 30, until, |hit, mark| {
        let Mark::Eocd(fields) = mark else {
            return true;
        };
        let p = hit - base;
        // Without ZIP64 the arithmetic (directory ends at the EOCD) decides without reading.
        if let Some((size, off)) = fields
            && size != 0xFFFF_FFFF
            && off != 0xFFFF_FFFF
            && u64::from(off) + u64::from(size) != p
        {
            return true;
        }
        tries += 1;
        if tries > MAX_TRIES {
            return false;
        }
        match eocd_at(s, p) {
            Some(found) => {
                out = found;
                false
            }
            None => true,
        }
    });
    out
}

/// Checks the EOCD at `p`: the central directory (also via ZIP64) ends exactly there.
fn eocd_at(s: &mut Src<'_>, p: u64) -> Option<(Outcome, &'static str)> {
    let e = s.peek(p, 22)?;
    let le32 = |o: usize| u64::from(u32::from_le_bytes([e[o], e[o + 1], e[o + 2], e[o + 3]]));
    let (cd_size, cd_off) = (le32(12), le32(16));
    let comment = u64::from(u16::from_le_bytes([e[20], e[21]]));
    let (cd_off, cd_size, cd_end) = if cd_off == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF {
        // ZIP64: locator directly before the EOCD; it names the offset of the ZIP64 EOCD.
        if p < 76 || !s.starts(p - 20, b"PK\x06\x07") {
            return None;
        }
        let z = s.le64(p - 12)?;
        if z.checked_add(56).is_none_or(|e| e > p) || !s.starts(z, b"PK\x06\x06") {
            return None;
        }
        (s.le64(z + 48)?, s.le64(z + 40)?, z)
    } else {
        (cd_off, cd_size, p)
    };
    if cd_off.checked_add(cd_size) != Some(cd_end)
        || cd_size == 0
        || !s.starts(cd_off, b"PK\x01\x02")
    {
        return None;
    }
    let ext = zip_kind(s, cd_off, cd_end);
    Some((Outcome::Complete(p + 22 + comment), ext))
}

/// Extension from the names in the central directory (office formats, apk, jar, epub).
pub(super) fn zip_kind(s: &mut Src<'_>, cd_off: u64, cd_end: u64) -> &'static str {
    let mut off = cd_off;
    let mut ext = "zip";
    for _ in 0..4096 {
        if off + 46 > cd_end || !s.starts(off, b"PK\x01\x02") {
            break;
        }
        let (Some(n), Some(x), Some(c)) = (s.le16(off + 28), s.le16(off + 30), s.le16(off + 32))
        else {
            break;
        };
        let name = s.get(off + 46, n.min(256) as usize).unwrap_or_default();
        match name {
            b"word/document.xml" => return "docx",
            b"xl/workbook.xml" => return "xlsx",
            b"ppt/presentation.xml" => return "pptx",
            b"AndroidManifest.xml" => return "apk",
            b"META-INF/MANIFEST.MF" => ext = "jar",
            b"mimetype" => {
                // Uncompressed directly after the first local header (ODF, EPUB).
                let mime = s.get(38, 64).unwrap_or_default();
                let has = |p: &[u8]| mime.windows(p.len()).any(|w| w == p);
                if has(b"opendocument.text") {
                    return "odt";
                } else if has(b"opendocument.spreadsheet") {
                    return "ods";
                } else if has(b"opendocument.presentation") {
                    return "odp";
                } else if has(b"epub+zip") {
                    return "epub";
                }
            }
            _ => {}
        }
        off += 46 + n + x + c;
    }
    ext
}

/// OLE2/Compound File (MS-CFB): length from the highest allocated sector number of the FAT.
pub(super) fn ole(s: &mut Src<'_>) -> (Outcome, &'static str) {
    const FREE: u64 = 0xFFFF_FFFF;
    const FAT_SECT: u64 = 0xFFFF_FFFD;
    const MAX_FAT: u64 = 1 << 16;
    let mut ext = "ole";
    let walk = |s: &mut Src<'_>, ext: &mut &'static str| -> Option<u64> {
        let shift = s.le16(30)?;
        if s.le16(28)? != 0xFFFE || !matches!(shift, 9 | 12) || s.le16(32)? != 6 {
            return None;
        }
        let ss = 1u64 << shift;
        let per = ss / 4;
        let at = |sector: u64| (sector + 1) * ss;
        let (n_fat, dir, mut difat, n_difat) = (s.le32(44)?, s.le32(48)?, s.le32(68)?, s.le32(72)?);
        if n_fat == 0 || n_fat > MAX_FAT || n_difat > MAX_FAT / 100 {
            return None;
        }
        // FAT sectors: 109 in the header, more via the DIFAT chain.
        let mut fats = Vec::new();
        for i in 0..109.min(n_fat) {
            fats.push(s.le32(76 + 4 * i)?);
        }
        let mut hops = 0;
        while (fats.len() as u64) < n_fat && difat < 0xFFFF_FFFA && hops <= n_difat {
            for i in 0..per - 1 {
                if (fats.len() as u64) < n_fat {
                    fats.push(s.le32(at(difat) + 4 * i)?);
                }
            }
            difat = s.le32(at(difat) + 4 * (per - 1))?;
            hops += 1;
        }
        if (fats.len() as u64) != n_fat {
            return None;
        }
        // The entry of every FAT sector in the FAT is FATSECT: checks the chain against itself.
        let first = fats[0];
        if first >= n_fat * per
            || s.le32(at(fats[(first / per) as usize]) + 4 * (first % per))? != FAT_SECT
        {
            return None;
        }
        let mut last = 0u64;
        for (k, &f) in fats.iter().enumerate().rev() {
            if f >= FREE - 5 {
                return None;
            }
            let sec = s.get(at(f), ss as usize)?;
            let used = sec
                .as_chunks::<4>()
                .0
                .iter()
                .rposition(|e| u64::from(u32::from_le_bytes([e[0], e[1], e[2], e[3]])) != FREE);
            if let Some(i) = used {
                last = k as u64 * per + i as u64;
                break;
            }
        }
        // Kind from the names in the root directory.
        if let Some(d) = s.get(at(dir), ss as usize) {
            let names: Vec<String> = d
                .as_chunks::<128>()
                .0
                .iter()
                .map(|e| {
                    let n = usize::from(u16::from_le_bytes([e[64], e[65]])).clamp(2, 64) - 2;
                    e[..n]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| char::from(c[0]))
                        .collect::<String>()
                })
                .collect();
            if names.first().map(String::as_str) != Some("Root Entry") {
                return None;
            }
            let has = |p: &str| names.iter().any(|n| n.starts_with(p));
            *ext = if has("WordDocument") {
                "doc"
            } else if has("Workbook") || has("Book") {
                "xls"
            } else if has("PowerPoint Document") {
                "ppt"
            } else if has("__substg1.0_") || has("__properties_version1.0") {
                "msg"
            } else {
                "ole"
            };
        }
        Some(at(last) + ss)
    };
    let out = match walk(s, &mut ext) {
        Some(len) if len <= s.limit => Outcome::Complete(len),
        Some(_) => Outcome::Open,
        None if s.short => Outcome::Open,
        None => Outcome::No,
    };
    (out, ext)
}
