//! usnjrnl extractor (ADR 0039): one row per entry of the NTFS change journal
//! (`$Extend/$UsnJrnl:$J`), USN_RECORD_V2 and V3. The sparse start of the stream (zeros) is
//! skipped; a record only counts if its length is plausible and its USN field matches its
//! offset.
//!
//! Columns: `usn`, `time` (FILETIME), `name`, `reasons` (text, `|`-separated, e.g.
//! `FILE_CREATE|CLOSE`), `reason` (number), `entry`/`sequence` (MFT reference of the file),
//! `parent_entry`/`parent_sequence`, `attributes`, `source_info`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::bytes::{le16, le32, le64};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct UsnExtractor;

const REASONS: [(u32, &str); 22] = [
    (0x1, "DATA_OVERWRITE"),
    (0x2, "DATA_EXTEND"),
    (0x4, "DATA_TRUNCATION"),
    (0x10, "NAMED_DATA_OVERWRITE"),
    (0x20, "NAMED_DATA_EXTEND"),
    (0x40, "NAMED_DATA_TRUNCATION"),
    (0x100, "FILE_CREATE"),
    (0x200, "FILE_DELETE"),
    (0x400, "EA_CHANGE"),
    (0x800, "SECURITY_CHANGE"),
    (0x1000, "RENAME_OLD_NAME"),
    (0x2000, "RENAME_NEW_NAME"),
    (0x4000, "INDEXABLE_CHANGE"),
    (0x8000, "BASIC_INFO_CHANGE"),
    (0x1_0000, "HARD_LINK_CHANGE"),
    (0x2_0000, "COMPRESSION_CHANGE"),
    (0x4_0000, "ENCRYPTION_CHANGE"),
    (0x8_0000, "OBJECT_ID_CHANGE"),
    (0x10_0000, "REPARSE_POINT_CHANGE"),
    (0x20_0000, "STREAM_CHANGE"),
    (0x40_0000, "TRANSACTED_CHANGE"),
    (0x8000_0000, "CLOSE"),
];

fn reasons(r: u32) -> String {
    REASONS
        .iter()
        .filter(|(b, _)| r & b != 0)
        .map(|(_, n)| *n)
        .collect::<Vec<_>>()
        .join("|")
}

/// A record at `p` (relative to `buf`, whose start lies at stream offset `base`).
fn record(buf: &[u8], p: usize, base: u64) -> Option<(usize, IndexMap<String, Value>)> {
    let len = le32(buf, p)? as usize;
    let major = le16(buf, p + 4)?;
    if !(60..=4096).contains(&len) || !len.is_multiple_of(8) || p + len > buf.len() {
        return None;
    }
    let mut m = IndexMap::new();
    let (entry, seq, pentry, pseq, rest) = match major {
        2 => {
            let f = le64(buf, p + 8)?;
            let pr = le64(buf, p + 16)?;
            (
                f & 0xFFFF_FFFF_FFFF,
                f >> 48,
                pr & 0xFFFF_FFFF_FFFF,
                pr >> 48,
                p + 24,
            )
        }
        3 => {
            // 128-bit references (ReFS/NTFS with large IDs): the lower 8 bytes.
            let f = le64(buf, p + 8)?;
            let pr = le64(buf, p + 24)?;
            (
                f & 0xFFFF_FFFF_FFFF,
                f >> 48,
                pr & 0xFFFF_FFFF_FFFF,
                pr >> 48,
                p + 40,
            )
        }
        _ => return None,
    };
    let usn = le64(buf, rest)?;
    if usn != base + p as u64 {
        return None;
    }
    let time = le64(buf, rest + 8)?;
    let reason = le32(buf, rest + 16)?;
    let source = le32(buf, rest + 20)?;
    let attrs = le32(buf, rest + 28)?;
    let nlen = usize::from(le16(buf, rest + 32)?);
    let noff = usize::from(le16(buf, rest + 34)?);
    // The name lies inside the record; a damaged offset must not pull in the next record.
    if noff.checked_add(nlen)? > len {
        return None;
    }
    let nb = buf.get(p + noff..p + noff + nlen)?;
    let name = crate::bytes::utf16le(nb);
    m.insert("usn".into(), Value::Int(usn as i64));
    m.insert("time".into(), Value::Int(time as i64));
    m.insert("name".into(), Value::Text(name));
    m.insert("reasons".into(), Value::Text(reasons(reason)));
    m.insert("reason".into(), Value::Int(i64::from(reason)));
    m.insert("entry".into(), Value::Int(entry as i64));
    m.insert("sequence".into(), Value::Int(seq as i64));
    m.insert("parent_entry".into(), Value::Int(pentry as i64));
    m.insert("parent_sequence".into(), Value::Int(pseq as i64));
    m.insert("attributes".into(), Value::Int(i64::from(attrs)));
    m.insert("source_info".into(), Value::Int(i64::from(source)));
    Some((len, m))
}

/// Does a record lie here, only with a USN that does not match its position?
fn is_displaced(buf: &[u8], p: usize, base: u64) -> bool {
    let (at, name) = match le16(buf, p + 4) {
        Some(2) => (p + 24, 60),
        Some(3) => (p + 40, 76),
        _ => return false,
    };
    let len = le32(buf, p).unwrap_or(0) as usize;
    let nlen = usize::from(le16(buf, at + 32).unwrap_or(0));
    le16(buf, p + 6) == Some(0)
        && le16(buf, at + 34) == Some(name)
        && nlen > 0
        && len == (usize::from(name) + nlen).next_multiple_of(8)
        && le64(buf, at).is_some_and(|u| u != base + p as u64)
}

const BLOCK: usize = 1 << 20;

/// From `p` (whose length field is zero) to the next position `p + 8k` with a non-zero length
/// field, or the first one where no 8 bytes are left – the same position as stepping 8 bytes
/// at a time. All-zero 4 KiB windows are skipped in one step (the sparse start of the stream
/// can be gigabytes of zeros); the comparison over a whole slice is vectorized.
fn skip_zeros(buf: &[u8], mut p: usize) -> usize {
    const PAGE: usize = 4096;
    while let Some(w) = buf.get(p..p + PAGE)
        && w.iter().all(|&b| b == 0)
    {
        p += PAGE;
    }
    while p + 8 <= buf.len() && buf[p..p + 4] == [0; 4] {
        p += 8;
    }
    p
}

impl Extractor for UsnExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        // Read block by block (the stream can be gigabytes in size and sparse at the start).
        let mut buf: Vec<u8> = Vec::with_capacity(2 * BLOCK);
        let mut base: u64 = 0; // stream offset of buf[0]
        let mut i = 0usize;
        // Records not counted because of their USN: a journal exported without its sparse start.
        let mut displaced = 0usize;
        let mut chunk = vec![0u8; BLOCK];
        loop {
            let n = file.read(&mut chunk)?;
            if n == 0 && buf.is_empty() {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            let last = n == 0;
            let mut p = 0usize;
            while p + 8 <= buf.len() {
                if le32(&buf, p) == Some(0) {
                    p = skip_zeros(&buf, p);
                    continue;
                }
                match record(&buf, p, base) {
                    Some((len, m)) => {
                        emit(Row {
                            source_ref: format!("usn:{}", base + p as u64),
                            node: Value::Map(m),
                            key: None,
                            index: Some(i),
                        })?;
                        i += 1;
                        p += len;
                    }
                    None => {
                        // Record extends past the end of the buffer: continue with the next block.
                        let len = le32(&buf, p).unwrap_or(0) as usize;
                        if !last && (60..=4096).contains(&len) && p + len > buf.len() {
                            break;
                        }
                        displaced += usize::from(is_displaced(&buf, p, base));
                        p += 8;
                    }
                }
            }
            if last {
                break;
            }
            base += p as u64;
            buf.drain(..p);
        }
        if displaced > 0 {
            ctx.report.borrow_mut().note(format!(
                "USN journal: {displaced} record(s) whose USN does not match their position were not read (journal exported without its empty start?)"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The records of a journal exported without its sparse start are recognized as such.
    #[test]
    fn displaced_records_are_recognized() {
        let rec = |usn: u64| {
            let mut r = vec![0u8; 72];
            r[0] = 72;
            r[4] = 2;
            r[24..32].copy_from_slice(&usn.to_le_bytes());
            r[56] = 10;
            r[58] = 60;
            for (i, b) in b"a.txt".iter().enumerate() {
                r[60 + 2 * i] = *b;
            }
            r
        };
        assert!(record(&rec(0), 0, 0).is_some());
        assert!(!is_displaced(&rec(0), 0, 0));
        assert!(record(&rec(4096), 0, 0).is_none());
        assert!(is_displaced(&rec(4096), 0, 0));
        assert!(!is_displaced(&[0x41; 80], 0, 0));
        assert!(!is_displaced(&[2, 0], 0, 0));
    }

    /// Zero skipping lands where 8-byte steps land, for any start alignment and run length.
    #[test]
    fn skip_zeros_matches_eight_byte_steps() {
        let naive = |b: &[u8], mut p: usize| {
            while p + 8 <= b.len() && le32(b, p) == Some(0) {
                p += 8;
            }
            p
        };
        for len in [0usize, 7, 8, 4095, 4096, 4104, 3 * 4096 + 40, 20_000] {
            for nz in [
                None,
                Some(4),
                Some(8),
                Some(4092),
                Some(4096),
                Some(8200),
                Some(12_328),
            ] {
                let mut b = vec![0u8; len];
                if let Some(i) = nz.filter(|&i| i < len) {
                    b[i] = 1;
                }
                for start in [0usize, 8, 16, 4088] {
                    if start + 8 <= len && le32(&b, start) == Some(0) {
                        assert_eq!(
                            skip_zeros(&b, start),
                            naive(&b, start),
                            "{len} {nz:?} {start}"
                        );
                    }
                }
            }
        }
    }

    /// V2 record at stream offset `at`, name "a.txt".
    fn v2(at: u64) -> Vec<u8> {
        let name: Vec<u8> = "a.txt".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (60 + name.len()).div_ceil(8) * 8;
        let mut r = vec![0u8; len];
        r[..4].copy_from_slice(&(len as u32).to_le_bytes());
        r[4..6].copy_from_slice(&2u16.to_le_bytes());
        r[8..16].copy_from_slice(&((1u64 << 48) | 42).to_le_bytes());
        r[16..24].copy_from_slice(&5u64.to_le_bytes());
        r[24..32].copy_from_slice(&at.to_le_bytes());
        r[40..44].copy_from_slice(&0x100u32.to_le_bytes());
        r[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        r[58..60].copy_from_slice(&60u16.to_le_bytes());
        r[60..60 + name.len()].copy_from_slice(&name);
        r
    }

    /// Records after megabytes of zeros, at 8-byte (not page) alignment and across a read
    /// block boundary, are all found.
    #[test]
    fn records_after_sparse_zeros() {
        let dir = tempfile::tempdir().expect("dir");
        let offsets = [2 * BLOCK as u64 + 3 * 4096 + 40, 3 * BLOCK as u64 - 32];
        let mut j = vec![0u8; 3 * BLOCK + 4096];
        for &o in &offsets {
            let r = v2(o);
            j[o as usize..o as usize + r.len()].copy_from_slice(&r);
        }
        std::fs::write(dir.path().join("J"), &j).expect("write");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let entry = img.entry("J").expect("entry").clone();
        let ctx = ExtractCtx {
            image: img.as_ref(),
            entry: &entry,
            catalog_root: dir.path(),
            sqlite_copies: None,
            shared: None,
            row_reads: None,
            variant: Default::default(),
            keychain: None,
            only_ref: None,
            key_column: None,
            report: Default::default(),
        };
        let spec: Source = serde_yaml::from_str("kind: usnjrnl\npath_glob: x").expect("spec");
        let mut f = img.open("J").expect("open");
        let mut refs = Vec::new();
        UsnExtractor
            .rows(&mut *f, &spec, &ctx, &mut |r| {
                refs.push(r.source_ref);
                Ok(())
            })
            .expect("rows");
        let want: Vec<String> = offsets.iter().map(|o| format!("usn:{o}")).collect();
        assert_eq!(refs, want);
    }

    #[test]
    fn reason_names() {
        assert_eq!(reasons(0x8000_0200), "FILE_DELETE|CLOSE");
        assert_eq!(reasons(0x2000), "RENAME_NEW_NAME");
    }
}
