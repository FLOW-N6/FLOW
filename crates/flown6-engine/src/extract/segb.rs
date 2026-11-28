//! segb extractor: Apple's SEGB containers (Biome streams), version 1 and 2.
//!
//! Layout according to the open-source readers ccl-segb (MIT) and segb-core (Apache-2.0), format
//! knowledge only, no code taken over (see THIRD_PARTY_LICENSES); not yet checked against files
//! of real devices (ADR 0010). All values little endian, times as `f64` in Cocoa seconds.
//!
//! - v1: 56-byte header (`u32` data end at 0, magic `SEGB` at 52), then entries aligned to 8
//!   bytes: `i32` length, `i32` state, `f64` time 1, `f64` time 2, `u32` CRC, `i32` unknown, data.
//! - v2: 32-byte header (magic at 0, `i32` count, `f64` creation time), entries aligned to 4
//!   bytes: `u32` CRC, `i32` unknown, data. At the end of the file 16 bytes per entry: `i32` end
//!   (relative to the end of the header), `i32` state, `f64` creation time.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::bytes::le32 as u32_at;
use crate::proto;
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub const MAGIC: &[u8; 4] = b"SEGB";
const V1_HEADER: usize = 56;
const V1_ENTRY: usize = 32;
const V2_HEADER: usize = 32;
const V2_ENTRY: usize = 8;
const V2_TRAILER: usize = 16;

const STATE_WRITTEN: i32 = 1;
const STATE_DELETED: i32 = 3;
/// Placeholder, in v2 usually without content.
const STATE_UNKNOWN: i32 = 4;

/// An entry of the container.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub state: i32,
    pub created: f64,
    /// v1 only.
    pub timestamp2: Option<f64>,
    pub crc32: u32,
    pub offset: usize,
    pub payload: Vec<u8>,
}

/// The container as read. `error` is set if the file could not be read further after `records`.
#[derive(Debug, Clone, PartialEq)]
pub struct Segb {
    pub version: u8,
    pub created: Option<f64>,
    pub records: Vec<Record>,
    pub error: Option<String>,
}

/// Recognises the container by its magic; v1 carries it at the end of the header, v2 at the start.
pub fn version_of(head: &[u8]) -> Option<u8> {
    if head.starts_with(MAGIC) {
        Some(2)
    } else if head.get(V1_HEADER - 4..V1_HEADER) == Some(MAGIC) {
        Some(1)
    } else {
        None
    }
}

fn i32_at(d: &[u8], at: usize) -> Option<i32> {
    u32_at(d, at).map(|v| v as i32)
}

fn f64_at(d: &[u8], at: usize) -> Option<f64> {
    Some(f64::from_le_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

pub fn parse(data: &[u8]) -> Result<Segb, ExtractError> {
    match version_of(data) {
        Some(1) => Ok(parse_v1(data)),
        Some(_) => parse_v2(data),
        None => Err(ExtractError::format("segb", "not a SEGB file")),
    }
}

fn parse_v1(data: &[u8]) -> Segb {
    let mut out = Segb {
        version: 1,
        created: None,
        records: Vec::new(),
        error: None,
    };
    // Data end from the header. If it lies before the end of the header or after the end of the file, only
    // what the file provides is read, and the discrepancy is recorded as an error on the file.
    let declared = u32_at(data, 0).unwrap_or(0) as usize;
    if declared < V1_HEADER {
        out.error = Some(format!(
            "data end in header ({declared}) lies before the end of the header ({V1_HEADER})"
        ));
        return out;
    }
    let end = declared.min(data.len());
    let mut pos = V1_HEADER;
    while pos < end {
        let (Some(len), Some(state), Some(t1), Some(t2), Some(crc32)) = (
            i32_at(data, pos),
            i32_at(data, pos + 4),
            f64_at(data, pos + 8),
            f64_at(data, pos + 16),
            u32_at(data, pos + 24),
        ) else {
            out.error = Some(format!("entry header at {pos} truncated"));
            return out;
        };
        // Data end reported too large: from here on the file is unused.
        if len == 0 && state == 0 {
            break;
        }
        let start = pos + V1_ENTRY;
        let stop = usize::try_from(len).ok().and_then(|l| start.checked_add(l));
        let Some(payload) = stop.and_then(|s| data.get(start..s)) else {
            out.error = Some(format!("entry at {pos}: invalid length {len}"));
            return out;
        };
        out.records.push(Record {
            state,
            created: t1,
            timestamp2: Some(t2),
            crc32,
            offset: start,
            payload: payload.to_vec(),
        });
        pos = (start + payload.len()).next_multiple_of(8);
    }
    if declared > data.len() {
        out.error = Some(format!(
            "data end in header ({declared}) lies after the end of the file ({})",
            data.len()
        ));
    }
    out
}

fn parse_v2(data: &[u8]) -> Result<Segb, ExtractError> {
    let bad = |d: String| ExtractError::format("segb", d);
    if data.len() < V2_HEADER {
        return Err(bad("header truncated".into()));
    }
    let count = i32_at(data, 4)
        .and_then(|c| usize::try_from(c).ok())
        .ok_or_else(|| bad("negative entry count".into()))?;
    let trailer = count
        .checked_mul(V2_TRAILER)
        .and_then(|t| data.len().checked_sub(t))
        .filter(|t| *t >= V2_HEADER)
        .ok_or_else(|| {
            bad(format!(
                "table with {count} entries does not fit into the file"
            ))
        })?;
    // The table grows from the end of the file; the data lies in the order of their end positions.
    let mut meta: Vec<(i32, i32, f64)> = (0..count)
        .filter_map(|i| {
            let at = trailer + i * V2_TRAILER;
            Some((
                i32_at(data, at)?,
                i32_at(data, at + 4)?,
                f64_at(data, at + 8)?,
            ))
        })
        .collect();
    meta.sort_by_key(|m| m.0);
    let mut out = Segb {
        version: 2,
        created: f64_at(data, 8),
        records: Vec::new(),
        error: None,
    };
    let mut pos = V2_HEADER;
    for (end, state, created) in meta {
        let Some(abs_end) = usize::try_from(end)
            .ok()
            .and_then(|e| e.checked_add(V2_HEADER))
        else {
            out.error = Some(format!("negative Endposition {end}"));
            break;
        };
        if abs_end > trailer || abs_end < pos + V2_ENTRY {
            // Placeholders carry no data; anything else is a damaged table.
            if state != STATE_UNKNOWN {
                out.error = Some(format!("entry ends at {abs_end}, position {pos}"));
            }
            continue;
        }
        let payload = &data[pos + V2_ENTRY..abs_end];
        let crc32 = u32_at(data, pos).unwrap_or(0);
        if !(state == STATE_UNKNOWN && payload.iter().all(|b| *b == 0)) {
            out.records.push(Record {
                state,
                created,
                timestamp2: None,
                crc32,
                offset: pos + V2_ENTRY,
                payload: payload.to_vec(),
            });
        }
        pos = abs_end.next_multiple_of(4);
    }
    Ok(out)
}

/// Writes a container (for synthetic fixtures); the CRC is recomputed.
pub fn write(segb: &Segb) -> Vec<u8> {
    let crc = |b: &[u8]| {
        let mut h = crc32fast::Hasher::new();
        h.update(b);
        h.finalize()
    };
    let mut out = Vec::new();
    if segb.version == 1 {
        out.resize(V1_HEADER, 0);
        out[V1_HEADER - 4..].copy_from_slice(MAGIC);
        for r in &segb.records {
            out.extend((r.payload.len() as i32).to_le_bytes());
            out.extend(r.state.to_le_bytes());
            out.extend(r.created.to_le_bytes());
            out.extend(r.timestamp2.unwrap_or(0.0).to_le_bytes());
            out.extend(crc(&r.payload).to_le_bytes());
            out.extend(0i32.to_le_bytes());
            out.extend(&r.payload);
            out.resize(out.len().next_multiple_of(8), 0);
        }
        let end = out.len() as u32;
        out[..4].copy_from_slice(&end.to_le_bytes());
    } else {
        out.extend(MAGIC);
        out.extend((segb.records.len() as i32).to_le_bytes());
        out.extend(segb.created.unwrap_or(0.0).to_le_bytes());
        out.resize(V2_HEADER, 0);
        let mut trailer = Vec::new();
        for r in &segb.records {
            out.extend(crc(&r.payload).to_le_bytes());
            out.extend(0i32.to_le_bytes());
            out.extend(&r.payload);
            trailer.extend(((out.len() - V2_HEADER) as i32).to_le_bytes());
            trailer.extend(r.state.to_le_bytes());
            trailer.extend(r.created.to_le_bytes());
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out.extend(trailer);
    }
    out
}

fn state_name(state: i32) -> String {
    match state {
        STATE_WRITTEN => "written".to_string(),
        STATE_DELETED => "deleted".to_string(),
        STATE_UNKNOWN => "unknown".to_string(),
        other => format!("state_{other}"),
    }
}

fn number(v: f64) -> Value {
    if v.is_finite() {
        Value::Float(v)
    } else {
        Value::Null
    }
}

/// The row node of an entry.
pub fn record_node(version: u8, r: &Record) -> Value {
    let mut h = crc32fast::Hasher::new();
    h.update(&r.payload);
    let mut m = IndexMap::new();
    m.insert("version".to_string(), Value::Int(i64::from(version)));
    m.insert("state".to_string(), Value::Text(state_name(r.state)));
    m.insert("deleted".to_string(), Value::Bool(r.state == STATE_DELETED));
    m.insert("created".to_string(), number(r.created));
    m.insert(
        "timestamp2".to_string(),
        r.timestamp2.map_or(Value::Null, number),
    );
    m.insert("crc32".to_string(), Value::Int(i64::from(r.crc32)));
    m.insert("crc_ok".to_string(), Value::Bool(h.finalize() == r.crc32));
    m.insert("offset".to_string(), Value::Int(r.offset as i64));
    m.insert("payload".to_string(), Value::Bytes(r.payload.clone()));
    Value::Map(m)
}

/// The whole container as a tree (inspection and sample).
pub fn parse_tree(data: &[u8]) -> Result<Value, ExtractError> {
    let segb = parse(data)?;
    let mut m = IndexMap::new();
    m.insert("version".to_string(), Value::Int(i64::from(segb.version)));
    m.insert(
        "records".to_string(),
        Value::List(
            segb.records
                .iter()
                .map(|r| {
                    let mut node = record_node(segb.version, r);
                    if let Value::Map(fields) = &mut node {
                        let p = Value::Proto(proto::decode(&r.payload));
                        fields.insert("payload".to_string(), p);
                    }
                    node
                })
                .collect(),
        ),
    );
    Ok(Value::Map(m))
}

pub struct SegbExtractor;

impl Extractor for SegbExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let data = read_all(file, "segb", ctx.entry.size)?;
        let segb = parse(&data)?;
        let steps = spec
            .records
            .as_deref()
            .map(crate::value::parse_path)
            .transpose()
            .map_err(|e| ExtractError::format("path", e.to_string()))?;
        for (i, r) in segb.records.iter().enumerate() {
            let mut node = record_node(segb.version, r);
            proto::apply_decode(&spec.decode, &mut node);
            let source_ref = format!("{}:{}", r.offset, r.payload.len());
            let Some(steps) = &steps else {
                emit(Row {
                    source_ref,
                    node,
                    key: None,
                    index: Some(i),
                })?;
                continue;
            };
            // `records` turns one entry into several rows; `from` stays relative to the entry
            // so that time and state remain reachable; the hit is under `item`.
            for (j, s) in crate::value::select(&node, steps).into_iter().enumerate() {
                let Value::Map(mut m) = node.clone() else {
                    continue;
                };
                m.insert("item".to_string(), s.value.clone());
                emit(Row {
                    source_ref: format!("{source_ref}{}", s.path.trim_start_matches('$')),
                    node: Value::Map(m),
                    key: None,
                    index: Some(j),
                })?;
            }
        }
        // What is readable has already been delivered; the rest of the file is reported as an error, never silently discarded.
        match segb.error {
            Some(e) => Err(ExtractError::format("segb", e)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(state: i32, created: f64, payload: &[u8]) -> Record {
        Record {
            state,
            created,
            timestamp2: None,
            crc32: 0,
            offset: 0,
            payload: payload.to_vec(),
        }
    }

    fn file(version: u8) -> Vec<u8> {
        write(&Segb {
            version,
            created: Some(800_000_000.0),
            records: vec![
                rec(STATE_WRITTEN, 812_000_000.5, b"abc"),
                rec(STATE_DELETED, 812_000_001.0, b"abcdefgh"),
                rec(STATE_WRITTEN, 812_000_002.0, b""),
            ],
            error: None,
        })
    }

    #[test]
    fn reads_both_versions_with_padding() {
        for version in [1, 2] {
            let s = parse(&file(version)).expect("parse");
            assert_eq!(s.version, version);
            assert_eq!(s.error, None);
            let got: Vec<_> = s
                .records
                .iter()
                .map(|r| (r.state, r.payload.as_slice()))
                .collect();
            assert_eq!(
                got,
                [(1, &b"abc"[..]), (3, b"abcdefgh"), (1, b"")],
                "v{version}"
            );
            assert_eq!(s.records[0].created, 812_000_000.5);
            assert_eq!(&file(version)[s.records[0].offset..][..3], b"abc");
        }
    }

    #[test]
    fn layout_matches_the_published_offsets() {
        let v1 = file(1);
        assert_eq!(&v1[52..56], MAGIC);
        assert_eq!(u32_at(&v1, 0), Some(v1.len() as u32));
        assert_eq!(i32_at(&v1, 56), Some(3)); // length of the first entry
        assert_eq!(i32_at(&v1, 60), Some(1)); // state
        assert_eq!(f64_at(&v1, 64), Some(812_000_000.5));
        assert_eq!(&v1[88..91], b"abc");
        assert_eq!(i32_at(&v1, 96), Some(8)); // 91 aligned to 8 bytes
        let v2 = file(2);
        assert_eq!(&v2[..4], MAGIC);
        assert_eq!(i32_at(&v2, 4), Some(3));
        assert_eq!(&v2[40..43], b"abc");
        assert_eq!(&v2[52..60], b"abcdefgh"); // 43 → 44, plus 8-byte entry header
        let trailer = v2.len() - 48;
        assert_eq!(i32_at(&v2, trailer), Some(11)); // end relative to the header, without alignment
        assert_eq!(i32_at(&v2, trailer + 4), Some(1));
        assert_eq!(f64_at(&v2, trailer + 8), Some(812_000_000.5));
    }

    #[test]
    fn crc_is_checked_not_enforced() {
        let mut data = file(2);
        data[40] ^= 0xff;
        let s = parse(&data).expect("parse");
        let Value::Map(m) = record_node(2, &s.records[0]) else {
            panic!()
        };
        assert_eq!(m["crc_ok"], Value::Bool(false));
        let Value::Map(m) = record_node(2, &s.records[1]) else {
            panic!()
        };
        assert_eq!(m["crc_ok"], Value::Bool(true));
    }

    #[test]
    fn truncated_files_keep_what_is_readable() {
        let full = file(1);
        let mut data = full[..100].to_vec();
        data[..4].copy_from_slice(&(full.len() as u32).to_le_bytes());
        let s = parse(&data).expect("parse");
        assert_eq!(s.records.len(), 1);
        assert!(s.error.expect("error").contains("truncated"));

        let mut bad = full.clone();
        bad[96..100].copy_from_slice(&(-1i32).to_le_bytes());
        let s = parse(&bad).expect("parse");
        assert_eq!(s.records.len(), 1);
        assert!(s.error.expect("error").contains("invalid length"));

        // Data end in the header does not match the file: what is there is read, with an error.
        let mut long = full.clone();
        long[..4].copy_from_slice(&(full.len() as u32 + 64).to_le_bytes());
        let s = parse(&long).expect("parse");
        assert_eq!(s.records.len(), 3);
        assert!(
            s.error
                .expect("error")
                .contains("after the end of the file")
        );
        let mut zero = full.clone();
        zero[..4].copy_from_slice(&0u32.to_le_bytes());
        let s = parse(&zero).expect("parse");
        assert!(s.records.is_empty());
        assert!(
            s.error
                .expect("error")
                .contains("before the end of the header")
        );

        let mut v2 = file(2);
        v2[4..8].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(parse(&v2).is_err());
    }

    #[test]
    fn empty_placeholders_are_dropped_unknown_states_stay() {
        let s = parse(&write(&Segb {
            version: 2,
            created: None,
            records: vec![rec(STATE_UNKNOWN, 0.0, &[0; 4]), rec(9, 1.0, b"x")],
            error: None,
        }))
        .expect("parse");
        assert_eq!(s.records.len(), 1);
        let Value::Map(m) = record_node(2, &s.records[0]) else {
            panic!()
        };
        assert_eq!(m["state"], Value::Text("state_9".into()));
    }

    #[test]
    fn rejects_other_files() {
        assert!(parse(b"plain text").is_err());
        assert_eq!(version_of(b"SEGB"), Some(2));
    }
}
