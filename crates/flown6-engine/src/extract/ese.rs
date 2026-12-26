//! ese extractor (ADR 0038): one row per record of the table(s) `source.table` of an
//! ESE database ([`crate::ese`]). Column names as in the database's catalog; NULL columns
//! are omitted. Extra columns: `_table` (table name, important for patterns like `Container_*`) and
//! `_deleted` (`true` for records marked as deleted).
//!
//! Values: integers as `integer` (`UnsignedLong`/`LongLong` unchanged, FILETIME stays a
//! number and is read in the field with `format: filetime`), `DateTime` (OLE date) as a point in time,
//! GUIDs as text, binary columns as bytes, multi-values as a list.
//!
//! `lookup` fetches values from another table (keys compared as text); `where`
//! (for all source kinds, see [`super`]) also sees the looked-up columns.
//!
//! `source_ref`: `<table>:<n>` (n = position in key order, from 0); the same value
//! is in the row as column `_ref` (unique key across several tables).

use super::shared::Parsed;
use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::ese::{DELETED_COLUMN, Ese, EseError, EseValue, RowsEnd};
use crate::value::Value;
use flown6_catalog::{Lookup, Source};
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

pub struct EseExtractor;

/// ESE is recognised by the signature `0x89ABCDEF` at offset 4.
pub fn is_ese(head: &[u8]) -> bool {
    head.get(4..8) == Some(&[0xEF, 0xCD, 0xAB, 0x89])
}

fn value(v: EseValue) -> Value {
    match v {
        EseValue::Null => Value::Null,
        EseValue::Bool(b) => Value::Bool(b),
        EseValue::Int(i) => Value::Int(i),
        EseValue::UInt(u) => {
            i64::try_from(u).map_or_else(|_| Value::Text(u.to_string()), Value::Int)
        }
        EseValue::Float(f) => Value::Float(f),
        // OLE date as a double: round to microseconds (a double is not more precise here;
        // otherwise 10:00:00 becomes 09:59:59.999999744).
        // Not a point in time (NaN, outside year 1..9999, e.g. from a damaged
        // record): the number stays as is instead of overflowing during conversion.
        EseValue::DateTime(s) if !(-62_135_596_800.0..253_402_300_800.0).contains(&s) => {
            if s.is_nan() {
                Value::Null
            } else {
                Value::Float(s)
            }
        }
        EseValue::DateTime(s) => Value::Date((s * 1e6).round() as i128 * 1000),
        EseValue::Text(t) | EseValue::Guid(t) => Value::Text(t),
        EseValue::Binary(b) => Value::Bytes(b),
        EseValue::Multi(m) => Value::List(m.into_iter().map(value).collect()),
    }
}

/// Key for matching (numbers and text treated alike).
fn key_text(v: &Value) -> String {
    match v {
        Value::Int(i) => i.to_string(),
        Value::Text(t) => t.clone(),
        Value::Bytes(b) => crate::bytes::hex(b),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// Value from the lookup table, read as UTF-16 text if requested.
fn lookup_value(v: Value, l: &Lookup) -> Value {
    match (v, l.text.as_deref()) {
        (Value::Bytes(b), Some("utf16")) if b.len() % 2 == 0 => {
            Value::Text(crate::bytes::utf16le(&b).trim_end_matches('\0').to_string())
        }
        (Value::Bytes(b), Some("sid")) => sid(&b).map_or(Value::Bytes(b), Value::Text),
        (v, _) => v,
    }
}

/// Binary SID → `S-1-5-21-…` (revision, count, 6 bytes authority big-endian, sub-authorities
/// 4 bytes little-endian each).
fn sid(b: &[u8]) -> Option<String> {
    let n = usize::from(*b.get(1)?);
    if b.len() != 8 + 4 * n || n > 15 {
        return None;
    }
    let auth = b[2..8].iter().fold(0u64, |a, &x| (a << 8) | u64::from(x));
    let mut s = format!("S-{}-{auth}", b[0]);
    for i in 0..n {
        let o = 8 + 4 * i;
        s.push_str(&format!(
            "-{}",
            u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
        ));
    }
    Some(s)
}

/// Does `name` match the pattern (`*` = any characters, otherwise exact)?
fn table_matches(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(p) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else {
            let Some(at) = rest.find(p) else { return false };
            rest = &rest[at + p.len()..];
        }
    }
    true
}

fn err(e: EseError) -> ExtractError {
    match e {
        EseError::Io(e) => ExtractError::Io(e),
        e => ExtractError::format("ese", e.to_string()),
    }
}

impl Extractor for EseExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let pattern = spec
            .table
            .as_deref()
            .ok_or_else(|| ExtractError::format("ese", "source.table missing"))?;
        let mut db = Ese::open(file).map_err(err)?;
        if db.broken_catalog_pages() > 0 {
            ctx.report.borrow_mut().note(format!(
                "ESE: {} page(s) of the catalog damaged: tables or columns may be missing",
                db.broken_catalog_pages()
            ));
        }
        // Tables whose long values exceed the limit (rows come anyway).
        let mut truncated: Vec<String> = Vec::new();
        // Lookup tables: name → (key as text → value).
        let mut lookups: Vec<(String, &Lookup, HashMap<String, Value>)> = Vec::new();
        for (name, l) in &spec.lookup {
            let mut map = HashMap::new();
            let key_col = l.match_.as_deref().unwrap_or(&l.key);
            let end = table_rows(&mut db, ctx, &l.table, &mut |r| {
                if let (Some(k), Some(v)) = (r.get(key_col), r.get(&l.column)) {
                    map.insert(
                        key_text(&value(k.clone())),
                        lookup_value(value(v.clone()), l),
                    );
                }
                true
            })?;
            note_broken(ctx, &l.table, &end);
            if end.long_values_truncated && !truncated.contains(&l.table) {
                truncated.push(l.table.clone());
            }
            lookups.push((name.clone(), l, map));
        }
        let tables: Vec<String> = db
            .tables()
            .iter()
            .filter(|t| table_matches(pattern, &t.name))
            .map(|t| t.name.clone())
            .collect();
        for t in tables {
            // Pass rows on immediately instead of collecting the whole table (SRUM and
            // WebCache tables easily have hundreds of thousands of records).
            let mut result = Ok(());
            let mut i = 0usize;
            let end = table_rows(&mut db, ctx, &t, &mut |r| {
                let r = r.into_owned();
                let mut m: IndexMap<String, Value> = IndexMap::with_capacity(r.len() + 2);
                m.insert("_table".to_string(), Value::Text(t.clone()));
                m.insert("_ref".to_string(), Value::Text(format!("{t}:{i}")));
                if !r.contains_key(DELETED_COLUMN) {
                    m.insert(DELETED_COLUMN.to_string(), Value::Bool(false));
                }
                for (k, v) in r {
                    m.insert(k, value(v));
                }
                for (name, l, map) in &lookups {
                    let v = m
                        .get(&l.key)
                        .and_then(|k| map.get(&key_text(k)))
                        .cloned()
                        .unwrap_or(Value::Null);
                    m.insert(name.clone(), v);
                }
                result = emit(Row {
                    source_ref: format!("{t}:{i}"),
                    node: Value::Map(m),
                    key: None,
                    index: Some(i),
                });
                i += 1;
                result.is_ok()
            });
            // After an error while passing rows on, reading did not continue.
            result?;
            let end = end?;
            note_broken(ctx, &t, &end);
            if end.long_values_truncated && !truncated.contains(&t) {
                truncated.push(t);
            }
        }
        if !truncated.is_empty() {
            return Err(ExtractError::format(
                "ese",
                format!(
                    "long values over {} MiB in {}: more are missing (rows delivered)",
                    crate::ese::MAX_LONG_VALUES >> 20,
                    truncated.join(", ")
                ),
            ));
        }
        Ok(())
    }
}

/// Notes the unreadable pages of a table: what they held is missing.
fn note_broken(ctx: &ExtractCtx<'_>, table: &str, end: &RowsEnd) {
    let mut report = ctx.report.borrow_mut();
    if end.broken_pages > 0 {
        report.note(format!(
            "ESE table {table}: {} page(s) damaged, rows are missing",
            end.broken_pages
        ));
    }
    if end.broken_long_value_pages > 0 {
        report.note(format!(
            "ESE table {table}: {} page(s) of long values damaged, some long values are empty",
            end.broken_long_value_pages
        ));
    }
}

/// A row as per [`Ese::rows`]: column name → value.
type EseRow = BTreeMap<String, EseValue>;

/// The rows of a table, for all descriptions of the same file.
struct TableRows {
    rows: Vec<EseRow>,
    end: RowsEnd,
}

/// Estimated memory footprint of a held row.
fn row_bytes(r: &EseRow) -> u64 {
    fn value_bytes(v: &EseValue) -> usize {
        match v {
            EseValue::Text(t) | EseValue::Guid(t) => t.len(),
            EseValue::Binary(b) => b.len(),
            EseValue::Multi(m) => m.iter().map(|x| 32 + value_bytes(x)).sum(),
            _ => 0,
        }
    }
    (48 + r
        .iter()
        .map(|(k, v)| 72 + k.len() + value_bytes(v))
        .sum::<usize>()) as u64
}

/// Passes the rows of `table` to `f` until `f` aborts with `false`. If several jobs read the
/// file, the table is read once and shared ([`super::shared`]) as long as it fits into the budget;
/// otherwise as a stream, without collecting it (SRUM and WebCache tables easily have
/// hundreds of thousands of records). On a read error in the middle of the table the rows up to
/// that point have been delivered.
fn table_rows<R: std::io::Read + std::io::Seek>(
    db: &mut Ese<R>,
    ctx: &ExtractCtx<'_>,
    table: &str,
    f: &mut dyn FnMut(Cow<'_, EseRow>) -> bool,
) -> Result<RowsEnd, ExtractError> {
    let mut failed: Option<EseError> = None;
    let shared = match ctx.shared {
        Some(cache) => cache.get(&ctx.entry.path, table, |room| {
            let mut rows = Vec::new();
            let mut full = false;
            let end = db.rows_until(table, &mut |r| {
                full = !room.grow(row_bytes(&r));
                if !full {
                    rows.push(r);
                }
                !full
            });
            if full {
                return Ok(Parsed::Decline);
            }
            Ok::<_, ExtractError>(match end {
                Ok(end) => Parsed::Share(TableRows { rows, end }),
                // Incomplete: only for this job, with its error.
                Err(e) => {
                    failed = Some(e);
                    Parsed::Private(TableRows {
                        rows,
                        end: RowsEnd::default(),
                    })
                }
            })
        })?,
        None => None,
    };
    match shared {
        Some(t) => {
            for r in &t.rows {
                if !f(Cow::Borrowed(r)) {
                    break;
                }
            }
            match failed {
                Some(e) => Err(err(e)),
                None => Ok(t.end),
            }
        }
        None => db.rows_until(table, &mut |r| f(Cow::Owned(r))).map_err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sids() {
        let b = [
            1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 0x01, 0xCA, 0x9A, 0x3B, 0x02, 0xCA, 0x9A, 0x3B,
            0x03, 0xCA, 0x9A, 0x3B, 0xE9, 3, 0, 0,
        ];
        assert_eq!(
            sid(&b).as_deref(),
            Some("S-1-5-21-1000000001-1000000002-1000000003-1001")
        );
        assert_eq!(
            sid(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]).as_deref(),
            Some("S-1-5-18")
        );
        assert_eq!(sid(&[1, 2, 0]), None);
    }

    /// A date from a damaged record does not overflow during conversion.
    #[test]
    fn dates_out_of_range_stay_numbers() {
        assert_eq!(value(EseValue::DateTime(0.0)), Value::Date(0));
        assert_eq!(
            value(EseValue::DateTime(1_700_000_000.5)),
            Value::Date(1_700_000_000_500_000_000)
        );
        assert_eq!(value(EseValue::DateTime(1e300)), Value::Float(1e300));
        assert_eq!(
            value(EseValue::DateTime(f64::NEG_INFINITY)),
            Value::Float(f64::NEG_INFINITY)
        );
        assert_eq!(value(EseValue::DateTime(f64::NAN)), Value::Null);
    }

    #[test]
    fn table_patterns() {
        assert!(table_matches("Container_*", "Container_12"));
        assert!(!table_matches("Container_*", "Containers"));
        assert!(table_matches("Containers", "Containers"));
        assert!(table_matches(
            "{D10CA2FE-*}",
            "{D10CA2FE-6FCF-4F6D-848E-B2E99266FA89}"
        ));
        assert!(!table_matches("A*B*C", "AxxBxx"));
        assert!(table_matches("A*B*C", "AxBxC"));
    }
}
