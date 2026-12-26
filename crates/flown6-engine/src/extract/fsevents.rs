//! fsevents extractor (ADR 0058): macOS file system events from `.fseventsd/<hex>` – one row
//! per event (path, event ID, flags), also for long-deleted files and removable media.
//!
//! Format according to public descriptions (incl. FSEventsParser): each file is gzip-compressed
//! and consists of pages with header `1SLD`/`2SLD`/`3SLD` (4 bytes), unknown (u32), page length
//! incl. header (u32, LE). An entry: path (NUL-terminated), event ID (u64 LE), flags (u32, big
//! endian – checked against real files), from v2
//! node ID (u64), from v3 an additional u32. Entries carry no time; the modification time of the file
//! (name = last event ID, hex) is the upper bound.
//!
//! Columns: `path`, `event_id`, `flags`, `flags_text`, `node_id`, `version`, `file_time` (Unix sec.).

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use std::io::Read;

pub struct FseventsExtractor;

const MAX: u64 = 64 << 20;

/// Flags of the on-disk format (fseventsd), bit → name.
const FLAGS: &[(u32, &str)] = &[
    (0x0000_0001, "FolderEvent"),
    (0x0000_0002, "Mount"),
    (0x0000_0004, "Unmount"),
    (0x0000_0020, "EndOfTransaction"),
    (0x0000_0800, "LastHardLinkRemoved"),
    (0x0000_1000, "HardLink"),
    (0x0000_4000, "SymbolicLink"),
    (0x0000_8000, "FileEvent"),
    (0x0001_0000, "PermissionChange"),
    (0x0002_0000, "ExtendedAttrModified"),
    (0x0004_0000, "ExtendedAttrRemoved"),
    (0x0010_0000, "DocumentRevisioning"),
    (0x0040_0000, "ItemCloned"),
    (0x0100_0000, "Created"),
    (0x0200_0000, "Removed"),
    (0x0400_0000, "InodeMetaMod"),
    (0x0800_0000, "Renamed"),
    (0x1000_0000, "Modified"),
    (0x2000_0000, "Exchange"),
    (0x4000_0000, "FinderInfoMod"),
    (0x8000_0000, "FolderCreated"),
];

pub(crate) fn flags_text(f: u32) -> String {
    FLAGS
        .iter()
        .filter(|(b, _)| f & b != 0)
        .map(|(_, n)| *n)
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug, PartialEq)]
pub(crate) struct Event {
    pub path: String,
    pub id: u64,
    pub flags: u32,
    pub node: Option<u64>,
    pub version: u8,
}

/// The events, and whether something that is not zeros was left unread (damaged or cut off page,
/// unknown page format).
pub(crate) fn parse(data: &[u8]) -> (Vec<Event>, bool) {
    let mut out = Vec::new();
    let mut p = 0usize;
    let mut unread = false;
    while p + 12 <= data.len() {
        let version = match &data[p..p + 4] {
            b"1SLD" => 1u8,
            b"2SLD" => 2,
            b"3SLD" => 3,
            _ => break,
        };
        let len =
            u32::from_le_bytes([data[p + 8], data[p + 9], data[p + 10], data[p + 11]]) as usize;
        if len < 12 {
            break;
        }
        unread |= p + len > data.len();
        let end = (p + len).min(data.len());
        let mut q = p + 12;
        let tail = match version {
            1 => 12,
            2 => 20,
            _ => 24,
        };
        while q < end {
            let Some(nul) = data[q..end].iter().position(|&b| b == 0) else {
                break;
            };
            let path = String::from_utf8_lossy(&data[q..q + nul]).into_owned();
            let r = q + nul + 1;
            if r + tail > end {
                break;
            }
            let id = u64::from_le_bytes(data[r..r + 8].try_into().unwrap_or_default());
            // The flags (unlike the event ID) are stored in reverse byte order; checked against
            // real files (files in the trash: "Removed, FileEvent", folders: "FolderEvent").
            let flags = u32::from_be_bytes(data[r + 8..r + 12].try_into().unwrap_or_default());
            let node = (version >= 2)
                .then(|| u64::from_le_bytes(data[r + 12..r + 20].try_into().unwrap_or_default()));
            out.push(Event {
                path,
                id,
                flags,
                node,
                version,
            });
            q = r + tail;
        }
        unread |= data[q..end].iter().any(|&b| b != 0);
        p = end;
    }
    unread |= data[p..].iter().any(|&b| b != 0);
    (out, unread)
}

impl Extractor for FseventsExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX {
            return Err(ExtractError::TooLarge {
                kind: "fsevents",
                size: ctx.entry.size,
                limit: MAX,
            });
        }
        let raw = read_all(file, "fsevents", ctx.entry.size)?;
        let mut incomplete = false;
        let data = if raw.starts_with(&[0x1f, 0x8b]) {
            let mut v = Vec::new();
            let r = flate2::read::MultiGzDecoder::new(&raw[..])
                .take(MAX * 8)
                .read_to_end(&mut v);
            // `InvalidInput`: no further gzip member, only something appended to the file.
            incomplete = v.len() as u64 >= MAX * 8
                || r.is_err_and(|e| e.kind() != std::io::ErrorKind::InvalidInput);
            v
        } else {
            raw
        };
        let (events, unread) = parse(&data);
        if incomplete || unread {
            ctx.report.borrow_mut().note(format!(
                "FSEvents: file damaged or of an unknown format, only {} event(s) were read",
                events.len()
            ));
        }
        for (i, e) in events.into_iter().enumerate() {
            let mut m = IndexMap::new();
            m.insert("path".into(), Value::Text(e.path));
            m.insert("event_id".into(), Value::Int(e.id as i64));
            m.insert("flags".into(), Value::Int(i64::from(e.flags)));
            m.insert("flags_text".into(), Value::Text(flags_text(e.flags)));
            m.insert(
                "node_id".into(),
                e.node.map_or(Value::Null, |n| Value::Int(n as i64)),
            );
            m.insert("version".into(), Value::Int(i64::from(e.version)));
            m.insert(
                "file_time".into(),
                ctx.entry.mtime.map_or(Value::Null, Value::Int),
            );
            emit(Row {
                source_ref: format!("event:{i}"),
                node: Value::Map(m),
                key: None,
                index: Some(i),
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(version: &[u8; 4], recs: &[(&str, u64, u32, u64)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (p, id, f, node) in recs {
            body.extend_from_slice(p.as_bytes());
            body.push(0);
            body.extend_from_slice(&id.to_le_bytes());
            body.extend_from_slice(&f.to_be_bytes());
            if version != b"1SLD" {
                body.extend_from_slice(&node.to_le_bytes());
            }
            if version == b"3SLD" {
                body.extend_from_slice(&0u32.to_le_bytes());
            }
        }
        let mut out = version.to_vec();
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&((body.len() + 12) as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn v2_and_v3_pages() {
        let mut d = page(b"2SLD", &[("Users/q/secret.docx", 100, 0x0200_8000, 77)]);
        d.extend(page(
            b"3SLD",
            &[
                ("Volumes/KITE", 101, 0x0000_0002, 0),
                ("Users/q/a b.txt", 102, 0x0900_8000, 9),
            ],
        ));
        let (e, unread) = parse(&d);
        assert!(!unread);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].path, "Users/q/secret.docx");
        assert_eq!(flags_text(e[0].flags), "FileEvent, Removed");
        assert_eq!(e[0].node, Some(77));
        assert_eq!(e[2].id, 102);
        assert_eq!(flags_text(e[2].flags), "FileEvent, Created, Renamed");
        assert_eq!(parse(b"garbage"), (Vec::new(), true));
    }

    #[test]
    fn corrupt_pages_do_not_panic() {
        let d = page(b"3SLD", &[("Users/q/a", 1, 2, 3), ("b", 4, 5, 6)]);
        for m in crate::value::corrupt_variants(&d, 3000) {
            let _ = parse(&m);
        }
    }
}
