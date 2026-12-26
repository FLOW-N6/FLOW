//! Typing: every field value passes through a converter derived from `type` + `format`.
//! Failures are not panics; the artifact gets an `error` column.

use crate::extract::Row;
use crate::proto::Proto;
use crate::time::{self, Num};
use crate::value::{Value, blob_json, lookup};
use flown6_catalog::{DatetimeFormat, Description, Field, FieldType};
use serde_json::{Map, Value as J};

/// A media item referenced by a field (blob content or path).
#[derive(Debug, Clone, PartialEq)]
pub enum MediaCandidate {
    /// `media`: the field is `media_ref` – the content becomes a media item even if it is not an image, audio
    /// or video (e.g. a decrypted attachment). For `blob` only media-like content.
    Blob {
        field: String,
        data: Vec<u8>,
        media: bool,
    },
    Path {
        field: String,
        path: String,
    },
}

#[derive(Debug, Clone)]
pub struct Converted {
    /// JSON of all typed fields, in declaration order.
    pub data: Map<String, J>,
    /// Primary point in time in nanoseconds UTC.
    pub ts: Option<i64>,
    /// Raw values of the datetime fields before conversion (Q2 of the canonical data layer), in
    /// declaration order; only fields with a value. Goes into `artifacts.time_raw`, not into `data`.
    pub time_raw: Map<String, J>,
    /// Raw values of the other fields whose value in `data` differs from the source (ADR 0088):
    /// failed conversion, code mapped through `values:`, `zero_null` placeholder. In declaration
    /// order; goes into `artifacts.raw_values`.
    pub raw_values: Map<String, J>,
    pub errors: Vec<String>,
    pub media: Vec<MediaCandidate>,
    /// Datetime fields (`tz: local`) whose value is local wall-clock time with an unknown zone,
    /// stored as if UTC (`artifacts.local_times`, schema 12); in declaration order.
    pub local_times: Vec<String>,
    /// The field `ts` came from when the primary time field was empty and `ts` fell back to the
    /// next timeline field with a value (`artifacts.ts_field`, schema 12, decision engine-F8).
    pub ts_field: Option<String>,
}

impl Converted {
    /// `time_raw` as JSON text, `None` without a datetime value.
    pub fn time_raw_text(&self) -> Option<String> {
        (!self.time_raw.is_empty()).then(|| J::Object(self.time_raw.clone()).to_string())
    }

    /// `raw_values` as JSON text, `None` without such a field.
    pub fn raw_values_text(&self) -> Option<String> {
        (!self.raw_values.is_empty()).then(|| J::Object(self.raw_values.clone()).to_string())
    }

    /// `local_times` as stored (comma-separated), `None` without such a field.
    pub fn local_times_text(&self) -> Option<String> {
        (!self.local_times.is_empty()).then(|| self.local_times.join(","))
    }

    pub fn error_text(&self) -> Option<String> {
        if self.errors.is_empty() {
            None
        } else {
            Some(self.errors.join("; "))
        }
    }
}

/// Note on a non-nullable time field whose value was a placeholder (0 or exactly Unix 0): the
/// record stays, but undated, instead of carrying an invented epoch date.
const ZERO_PLACEHOLDER: &str = "0 placeholder, no point in time";

pub fn convert_row(d: &Description, row: &Row) -> Converted {
    let mut out = Converted {
        data: Map::new(),
        ts: None,
        time_raw: Map::new(),
        raw_values: Map::new(),
        errors: Vec::new(),
        media: Vec::new(),
        local_times: Vec::new(),
        ts_field: None,
    };
    let primary = d.primary_time_field();
    // Points in time of the datetime fields with a value, for the fallback of `ts`.
    let mut times: Vec<(&str, i64)> = Vec::new();
    for (name, f) in &d.fields {
        let raw = lookup(&row.node, row.key.as_deref(), row.index, &f.from);
        // `raw: <column>`: the untouched source value of a field that the query computes (unit
        // scaled by a `CASE`, decision engine-F11) is its raw value, not the computed one.
        let untouched = f.raw.as_deref().and_then(|c| {
            lookup(&row.node, row.key.as_deref(), row.index, c)
                .filter(|v| !matches!(v, Value::Null))
        });
        // `zero_null`: 0 means "not set". For time fields with a numeric format this always
        // applies, nullable or not: a 0 is a placeholder, not a point in time (otherwise
        // 1970-01-01, 2001-01-01, 1601-01-01 … would be invented, Q6). In a non-nullable field the
        // record keeps a note instead of a made-up date.
        let numeric_time = f.ty == FieldType::Datetime
            && f.format.is_some_and(|x| {
                x != flown6_catalog::model::DatetimeFormat::Iso8601
                    && x != flown6_catalog::model::DatetimeFormat::Clf
            });
        let zero_null = f.zero_null || numeric_time;
        let mut placeholder = false;
        let zero = match &raw {
            Some(Value::Int(0)) => true,
            Some(Value::Float(z)) => *z == 0.0,
            // Also `0.0` and the like, but only as a point in time (a text field keeps it).
            Some(Value::Text(t)) => {
                t.trim() == "0" || (numeric_time && t.trim().parse::<f64>() == Ok(0.0))
            }
            // Protobuf fixed64/fixed32: all bits zero is 0 as an integer and as a float.
            Some(Value::Proto(Proto::Varint(0) | Proto::I64(0) | Proto::I32(0))) => true,
            _ => false,
        };
        let raw = match raw {
            Some(v) if zero_null && zero => {
                // The placeholder is empty in `data`, but the raw value the source held (0, not
                // NULL) stays in `time_raw`.
                placeholder = true;
                if f.ty == FieldType::Datetime {
                    out.time_raw.insert(name.clone(), raw_time(&v));
                } else {
                    out.raw_values.insert(name.clone(), raw_value(&v));
                }
                Some(Value::Null)
            }
            r => r,
        };
        let v = match raw {
            None => {
                if !f.nullable {
                    out.errors
                        .push(format!("{name}: source `{}` missing", f.from));
                }
                J::Null
            }
            Some(Value::Null) => {
                if !f.nullable {
                    out.errors.push(if placeholder {
                        format!("{name}: {ZERO_PLACEHOLDER}")
                    } else {
                        format!("{name}: NULL in non-nullable field")
                    });
                }
                J::Null
            }
            // `media_ref` with several files (all attachments of a message, ADR 0085): every
            // path becomes a medium of the record; the field keeps the list.
            Some(Value::List(items)) if f.ty == FieldType::MediaRef => {
                let paths: Vec<String> = items
                    .iter()
                    .filter_map(|x| to_text(x).ok())
                    .filter(|p| !p.is_empty())
                    .collect();
                out.media
                    .extend(paths.iter().map(|path| MediaCandidate::Path {
                        field: name.clone(),
                        path: path.clone(),
                    }));
                if paths.is_empty() {
                    J::Null
                } else {
                    J::Array(paths.into_iter().map(J::String).collect())
                }
            }
            Some(v) => {
                if f.ty == FieldType::Datetime {
                    out.time_raw.insert(name.clone(), raw_time(&v));
                }
                match convert_value(name, f, &v, d, row) {
                    // Exactly Unix 0 (1970-01-01T00:00:00Z) in a time field is a placeholder
                    // (e.g. Cocoa −978307200), not an event; the raw value stays in `time_raw`.
                    // A non-nullable field notes it instead of carrying a made-up date.
                    Ok((_, Some(0), _)) if f.ty == FieldType::Datetime => {
                        if !f.nullable {
                            out.errors.push(format!("{name}: {ZERO_PLACEHOLDER}"));
                        }
                        J::Null
                    }
                    Ok((j, ns, media)) => {
                        // A code mapped through `values:`: the code itself is the raw value.
                        if !f.values.is_empty()
                            && let J::String(mapped) = &j
                            && let Ok(t) = to_text(&v)
                            && f.values.get(&t).is_some_and(|m| m == mapped && *m != t)
                        {
                            out.raw_values.insert(name.clone(), raw_value(&v));
                        }
                        if let Some(x) = ns.and_then(|x| i64::try_from(x).ok()) {
                            if Some(name.as_str()) == primary {
                                out.ts = Some(x);
                            }
                            times.push((name.as_str(), x));
                            // `tz: local` without an offset of the value's own: wall-clock time
                            // of the device, zone unknown, kept as if UTC and marked.
                            if f.tz.as_deref() == Some(flown6_catalog::model::TZ_LOCAL)
                                && !has_own_offset(&v, f)
                            {
                                out.local_times.push(name.clone());
                            }
                        }
                        if let Some(m) = media {
                            out.media.push(m);
                        }
                        j
                    }
                    // Placeholder times beyond year 1..9999 (Apple distantFuture, cookies with
                    // "infinite" expiry) are empty in a nullable time field, not an error; the
                    // raw value stays in `time_raw`. Matched on the error's own text so a
                    // rewording of `TimeError::OutOfRange` cannot silently break this.
                    Err(e)
                        if f.nullable
                            && f.ty == FieldType::Datetime
                            && e.contains(&time::TimeError::OutOfRange.to_string()) =>
                    {
                        J::Null
                    }
                    Err(e) => {
                        out.errors.push(format!("{name}: {e}"));
                        // The error names at most 24 characters of the value; the raw value
                        // itself stays (datetime fields already keep it in `time_raw`).
                        if f.ty != FieldType::Datetime {
                            out.raw_values.insert(name.clone(), raw_value(&v));
                        }
                        J::Null
                    }
                }
            }
        };
        if let Some(u) = untouched {
            if f.ty == FieldType::Datetime {
                out.time_raw.insert(name.clone(), raw_time(&u));
            } else {
                let r = raw_value(&u);
                if r != v {
                    out.raw_values.insert(name.clone(), r);
                }
            }
        }
        out.data.insert(name.clone(), v);
    }
    // `ts` falls back to the next timeline field with a value when the primary time is empty
    // (canonical layer 4.2: coalesce of the times); the field is recorded.
    if out.ts.is_none() {
        for tl in d.timeline_fields() {
            if Some(tl) == primary {
                continue;
            }
            if let Some((n, x)) = times.iter().find(|(n, _)| *n == tl) {
                out.ts = Some(*x);
                out.ts_field = Some((*n).to_string());
                break;
            }
        }
    }
    out
}

/// Does the value of a datetime field carry its own UTC offset (ISO `Z`/`+01:00`, `%z` of a
/// pattern, CLF), or is it an absolute point in time (plist date)? Then `tz` does not apply.
fn has_own_offset(v: &Value, f: &Field) -> bool {
    if matches!(v, Value::Date(_)) {
        return true;
    }
    let Ok(s) = to_text(v) else {
        return false;
    };
    match f.format {
        Some(DatetimeFormat::Iso8601) => time::parse_iso(&s).is_ok_and(|(_, o)| o.is_some()),
        Some(DatetimeFormat::Clf) => time::parse_clf(&s).is_ok_and(|(_, o)| o.is_some()),
        Some(DatetimeFormat::Pattern) => {
            flown6_catalog::pattern::parse(f.pattern.as_deref().unwrap_or(""), &s)
                .is_ok_and(|p| p.offset_s.is_some())
        }
        _ => false,
    }
}

/// Raw value of a time field as the source delivered it: numbers as numbers, text as text, bytes as
/// text (UTF-8) or `0x…` (at most 64 bytes), already typed data (plist) as ISO text.
fn raw_time(v: &Value) -> J {
    let bytes = |b: &[u8]| match std::str::from_utf8(b) {
        Ok(s) if !s.contains('\0') => J::String(s.to_string()),
        _ => {
            let hex = flown6_catalog::hex(&b[..b.len().min(64)]);
            J::String(format!("0x{hex}{}", if b.len() > 64 { "…" } else { "" }))
        }
    };
    match v {
        Value::Bytes(b) => bytes(b),
        Value::Proto(Proto::Len { bytes: b, .. }) => bytes(b),
        Value::Proto(Proto::Varint(u) | Proto::I64(u)) => J::from(*u),
        Value::Proto(Proto::I32(u)) => J::from(*u),
        other => other.to_json(),
    }
}

/// Largest raw value kept in `raw_values`: text up to this many characters, bytes up to this many
/// bytes (as `0x…` hex); longer values are cut and end in `…`.
const RAW_TEXT_MAX: usize = 4096;
const RAW_BYTES_MAX: usize = 1024;

/// Raw value of a non-datetime field as the source delivered it (`raw_values`): numbers and
/// booleans as such, text as text, bytes as text (UTF-8 without NUL) or `0x…`, structured values
/// as JSON; long values are cut (see [`RAW_TEXT_MAX`]).
fn raw_value(v: &Value) -> J {
    let text = |s: &str| {
        if s.chars().count() > RAW_TEXT_MAX {
            J::String(format!(
                "{}…",
                s.chars().take(RAW_TEXT_MAX).collect::<String>()
            ))
        } else {
            J::String(s.to_string())
        }
    };
    let bytes = |b: &[u8]| match std::str::from_utf8(b) {
        Ok(s) if !s.contains('\0') => text(s),
        _ => {
            let hex = flown6_catalog::hex(&b[..b.len().min(RAW_BYTES_MAX)]);
            J::String(format!(
                "0x{hex}{}",
                if b.len() > RAW_BYTES_MAX { "…" } else { "" }
            ))
        }
    };
    match v {
        Value::Text(s) => text(s),
        Value::Bytes(b) => bytes(b),
        Value::Proto(Proto::Len { bytes: b, .. }) => bytes(b),
        Value::Proto(Proto::Varint(u) | Proto::I64(u)) => J::from(*u),
        Value::Proto(Proto::I32(u)) => J::from(*u),
        Value::List(_) | Value::Map(_) => {
            let j = v.to_json();
            let t = j.to_string();
            if t.len() > RAW_TEXT_MAX { text(&t) } else { j }
        }
        Value::Float(f) if !f.is_finite() => J::String(f.to_string()),
        other => other.to_json(),
    }
}

type ConvResult = Result<(J, Option<i128>, Option<MediaCandidate>), String>;

fn convert_value(name: &str, f: &Field, v: &Value, d: &Description, row: &Row) -> ConvResult {
    let plain = |j: J| Ok((j, None, None));
    let unzigzagged;
    let v = if f.zigzag {
        let Value::Proto(Proto::Varint(u)) = v else {
            return Err(format!("zigzag: {} is not a varint", v.type_name()));
        };
        unzigzagged = Value::Int((u >> 1) as i64 ^ -((u & 1) as i64));
        &unzigzagged
    } else {
        v
    };
    // Numbers, booleans and points in time as text in bytes (plist `data`, e.g. keychain:
    // `"1"`, `"443"`, `"20260102030405.000000Z"`) are read like text. Binary bytes stay bytes.
    let as_text;
    let v = match v {
        Value::Bytes(b)
            if matches!(
                f.ty,
                FieldType::Integer | FieldType::Float | FieldType::Boolean | FieldType::Datetime
            ) && b.len() <= 64
                && let Ok(s) = std::str::from_utf8(b) =>
        {
            as_text = Value::Text(s.trim_end_matches('\0').to_string());
            &as_text
        }
        _ => v,
    };
    match f.ty {
        FieldType::String => match v {
            Value::Bytes(b) if f.binary_as_hex && looks_binary(b) => plain(J::String(hex_text(b))),
            Value::Proto(Proto::Len { bytes, .. }) if f.binary_as_hex && looks_binary(bytes) => {
                plain(J::String(hex_text(bytes)))
            }
            _ => {
                let t = to_text(v)?;
                plain(J::String(match f.values.get(&t) {
                    Some(mapped) => mapped.clone(),
                    None => t,
                }))
            }
        },
        FieldType::Integer => plain(J::from(to_int(v)?)),
        FieldType::Float => {
            let x = to_float(v)?;
            plain(
                serde_json::Number::from_f64(x)
                    .map(J::Number)
                    .ok_or("not a finite number")?,
            )
        }
        FieldType::Boolean => plain(J::Bool(to_bool(v)?)),
        FieldType::Datetime => {
            let format = f.format.ok_or("format missing")?;
            let ns = to_datetime(v, format, f.tz.as_deref(), f.pattern.as_deref(), d, row)?;
            Ok((J::String(time::format_iso(ns)), Some(ns), None))
        }
        FieldType::Blob => {
            let b = to_bytes(v)?;
            let j = blob_json(&b);
            Ok((
                j,
                None,
                Some(MediaCandidate::Blob {
                    field: name.to_string(),
                    data: b,
                    media: false,
                }),
            ))
        }
        FieldType::MediaRef => match v {
            Value::Bytes(b) => Ok((
                blob_json(b),
                None,
                Some(MediaCandidate::Blob {
                    field: name.to_string(),
                    data: b.clone(),
                    media: true,
                }),
            )),
            other => {
                let p = to_text(other)?;
                if p.is_empty() {
                    return plain(J::Null);
                }
                Ok((
                    J::String(p.clone()),
                    None,
                    Some(MediaCandidate::Path {
                        field: name.to_string(),
                        path: p,
                    }),
                ))
            }
        },
        FieldType::Json => match v {
            Value::Text(s) => serde_json::from_str::<J>(s)
                .map(|j| (j, None, None))
                .map_err(|e| format!("not JSON: {e}")),
            Value::Bytes(b) => serde_json::from_slice::<J>(b)
                .map(|j| (j, None, None))
                .map_err(|e| format!("not JSON: {e}")),
            other => plain(other.to_json()),
        },
    }
}

/// For `binary_as_hex`: not UTF-8, or control characters other than tab/line break (trailing
/// NUL bytes do not count, they are dropped from text anyway).
fn looks_binary(b: &[u8]) -> bool {
    let t = b.strip_suffix(&[0]).map_or(b, |_| {
        let end = b.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
        &b[..end]
    });
    match std::str::from_utf8(t) {
        Err(_) => true,
        Ok(s) => s
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')),
    }
}

/// `0x` and the bytes in lower-case hex (`binary_as_hex`).
fn hex_text(b: &[u8]) -> String {
    let mut s = String::with_capacity(2 + b.len() * 2);
    s.push_str("0x");
    s.push_str(&crate::bytes::hex(b));
    s
}

fn to_text(v: &Value) -> Result<String, String> {
    Ok(match v {
        Value::Text(s) => s.clone(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{}", *f as i64)
            } else {
                f.to_string()
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Bytes(b) => match std::str::from_utf8(b) {
            Ok(s) => s.trim_end_matches('\0').to_string(),
            Err(_) => return Err(format!("blob ({} bytes) is not UTF-8 text", b.len())),
        },
        Value::Date(ns) => time::format_iso(*ns),
        Value::List(_) | Value::Map(_) => v.to_json().to_string(),
        Value::Null => String::new(),
        Value::Proto(Proto::Len { bytes, .. }) => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => return Err(format!("blob ({} bytes) is not UTF-8 text", bytes.len())),
        },
        Value::Proto(_) => to_int(v)?.to_string(),
    })
}

fn to_int(v: &Value) -> Result<i64, String> {
    match v {
        Value::Int(i) => Ok(*i),
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 9.2e18 => Ok(*f as i64),
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Text(s) => {
            let t = s.trim();
            // Hex with `0x` (e.g. Amcache under Windows 10 1607: Size as REG_SZ "0x1c8b68").
            let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"));
            match hex {
                Some(h) => u64::from_str_radix(h, 16).map(|u| u as i64).ok(),
                None => t.parse::<i64>().ok(),
            }
            .ok_or_else(|| format!("`{}` is not an integer", short(s)))
        }
        Value::Proto(Proto::Varint(u) | Proto::I64(u)) => Ok(*u as i64),
        Value::Proto(Proto::I32(u)) => Ok(i64::from(*u as i32)),
        // A point in time (ns since the Unix epoch, e.g. a file time with milliseconds) as an
        // integer: Unix seconds, the same value the field has without sub-second precision.
        Value::Date(ns) => {
            i64::try_from(ns.div_euclid(1_000_000_000)).map_err(|_| "date out of range".to_string())
        }
        other => Err(format!("{} is not an integer", other.type_name())),
    }
}

fn to_float(v: &Value) -> Result<f64, String> {
    match v {
        Value::Int(i) => Ok(*i as f64),
        Value::Float(f) if f.is_finite() => Ok(*f),
        Value::Text(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .ok_or_else(|| format!("`{}` is not a number", short(s))),
        Value::Proto(Proto::Varint(u)) => Ok(*u as i64 as f64),
        Value::Proto(Proto::I64(u)) => Some(f64::from_bits(*u))
            .filter(|f| f.is_finite())
            .ok_or_else(|| "8-byte value is not a finite number".to_string()),
        Value::Proto(Proto::I32(u)) => Some(f64::from(f32::from_bits(*u)))
            .filter(|f| f.is_finite())
            .ok_or_else(|| "4-byte value is not a finite number".to_string()),
        other => Err(format!("{} is not a number", other.type_name())),
    }
}

fn to_bool(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Int(i) => Ok(*i != 0),
        Value::Float(f) => Ok(*f != 0.0),
        Value::Proto(Proto::Varint(u)) => Ok(*u != 0),
        Value::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "y" | "on" => Ok(true),
            "false" | "0" | "no" | "n" | "off" | "" => Ok(false),
            _ => Err(format!("`{}` is not a boolean", short(s))),
        },
        other => Err(format!("{} is not a boolean", other.type_name())),
    }
}

fn to_bytes(v: &Value) -> Result<Vec<u8>, String> {
    match v {
        Value::Bytes(b) => Ok(b.clone()),
        Value::Text(s) => Ok(s.as_bytes().to_vec()),
        Value::Proto(Proto::Len { bytes, .. }) => Ok(bytes.clone()),
        other => Err(format!("{} is not a blob", other.type_name())),
    }
}

/// Time value from protobuf: 8-byte values in second or day formats are `double`, in finer
/// units integers; 4-byte values and varints always integers.
fn proto_time(p: &Proto, format: DatetimeFormat) -> Result<Num, String> {
    match p {
        Proto::I64(u)
            if matches!(
                format,
                DatetimeFormat::UnixS | DatetimeFormat::AppleCocoaS | DatetimeFormat::OleDate
            ) =>
        {
            Ok(Num::Float(f64::from_bits(*u)))
        }
        Proto::I64(u) | Proto::Varint(u) => Ok(Num::Int(i128::from(*u as i64))),
        Proto::I32(u) => Ok(Num::Int(i128::from(*u as i32))),
        Proto::Len { .. } => Err("blob is not a time value".to_string()),
    }
}

fn to_num(v: &Value) -> Result<Num, String> {
    match v {
        Value::Int(i) => Ok(Num::Int(i128::from(*i))),
        Value::Float(f) => Ok(Num::Float(*f)),
        Value::Text(s) => Num::parse(s).ok_or_else(|| format!("`{}` is not a number", short(s))),
        Value::Bool(_)
        | Value::Bytes(_)
        | Value::List(_)
        | Value::Map(_)
        | Value::Null
        | Value::Proto(_)
        | Value::Date(_) => Err(format!("{} is not a time value", v.type_name())),
    }
}

/// Days from 1899-12-30 (`ole_date`) to 1904-01-01, day 0 of the 1904 date system of Excel.
const DAYS_1904: f64 = 1462.0;

/// Row of a workbook with the 1904 date system ([`crate::extract::table::DATE_1904`])?
fn date1904(row: &Row) -> bool {
    matches!(&row.node, Value::Map(m)
        if matches!(m.get(crate::extract::table::DATE_1904), Some(Value::Bool(true))))
}

fn num_f64(n: Num) -> f64 {
    match n {
        Num::Int(i) => i as f64,
        Num::Float(f) => f,
    }
}

/// Upper bound (exclusive) for an offset in seconds from a `tz` field: 19 hours.
const MAX_OFFSET_S: u64 = 19 * 3600;

fn to_datetime(
    v: &Value,
    format: DatetimeFormat,
    tz: Option<&str>,
    pattern: Option<&str>,
    d: &Description,
    row: &Row,
) -> Result<i128, String> {
    // Absolute points in time (plist <date>) need no format interpretation.
    if let Value::Date(ns) = v {
        return time::check_range(*ns).map_err(|e| e.to_string());
    }
    let (local, own_offset) = if format == DatetimeFormat::Iso8601 {
        let s = to_text(v)?;
        time::parse_iso(&s).map_err(|e| e.to_string())?
    } else if format == DatetimeFormat::Clf {
        let s = to_text(v)?;
        time::parse_clf(&s).map_err(|e| e.to_string())?
    } else if format == DatetimeFormat::Pattern {
        // ADR 0089: text in the layout of `pattern`; `%z` gives the offset, else `tz`.
        let s = to_text(v)?;
        let p = flown6_catalog::pattern::parse(pattern.unwrap_or(""), &s)?;
        let local = time::check_range(p.local_ns).map_err(|e| e.to_string())?;
        (local, p.offset_s)
    } else {
        let mut n = match v {
            Value::Proto(p) => proto_time(p, format)?,
            other => to_num(other)?,
        };
        if format == DatetimeFormat::OleDate && date1904(row) {
            n = Num::Float(DAYS_1904 + num_f64(n));
        }
        (
            time::epoch_to_ns(format, n).map_err(|e| e.to_string())?,
            None,
        )
    };
    let offset = match own_offset {
        Some(o) => o,
        None => match tz {
            // `local`: wall-clock time kept as if UTC, marked per record (`convert_row`).
            None | Some("utc" | flown6_catalog::model::TZ_LOCAL) => 0,
            Some(field) => {
                let src = d
                    .fields
                    .get(field)
                    .ok_or_else(|| format!("tz field `{field}` missing"))?;
                let seconds = match lookup(&row.node, row.key.as_deref(), row.index, &src.from) {
                    Some(Value::Int(s)) => s,
                    Some(Value::Float(s)) if s.is_finite() => s as i64,
                    Some(Value::Text(t)) => match t.trim().parse::<i64>() {
                        Ok(s) => s,
                        Err(_) => time::parse_offset(&t).map_err(|e| e.to_string())?,
                    },
                    Some(Value::Null) | None => {
                        return Err(format!("time zone from `{field}` missing"));
                    }
                    Some(o) => {
                        return Err(format!("time zone from `{field}` is {}", o.type_name()));
                    }
                };
                // As with `+HH:MM` (at most 18:59): a larger offset is not an offset in
                // seconds (minutes, milliseconds, timestamps) and would yield a wrong point in time.
                if seconds.unsigned_abs() >= MAX_OFFSET_S {
                    return Err(format!(
                        "time zone from `{field}`: {seconds} is not an offset in seconds"
                    ));
                }
                seconds
            }
        },
    };
    // The shift can lead out of range at the edge (year 0 or 10000).
    time::check_range(local - i128::from(offset) * 1_000_000_000).map_err(|e| e.to_string())
}

fn short(s: &str) -> String {
    // Error messages contain at most 24 characters of the value (they end up in the run report).
    let t: String = s.chars().take(24).collect();
    if t.len() < s.len() {
        format!("{t}…")
    } else {
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    #[test]
    fn int_from_hex_text() {
        assert_eq!(to_int(&Value::Text("0x1c8b68".into())), Ok(0x1c8b68));
        assert_eq!(to_int(&Value::Text(" 0X10 ".into())), Ok(16));
        assert_eq!(to_int(&Value::Text("42".into())), Ok(42));
        assert!(to_int(&Value::Text("0xZZ".into())).is_err());
    }

    #[test]
    fn int_from_date_is_unix_seconds() {
        // File time with milliseconds (schema 12) read as `type: integer`.
        assert_eq!(
            to_int(&Value::Date(1_772_000_000_250_000_000)),
            Ok(1_772_000_000)
        );
        assert_eq!(to_int(&Value::Date(-1_500_000_000)), Ok(-2));
    }

    const YAML: &str = r#"
schema: 1
id: android/com.x/msgs
version: 1
app: { package: com.x, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1" }
fields:
  id: { from: id, type: string, key: true }
  ts: { from: ts, type: datetime, format: unix_ms, tz: utc }
  local: { from: lt, type: datetime, format: iso8601, tz: zone, nullable: true }
  zone: { from: zone, type: string, nullable: true }
  n: { from: n, type: integer }
  ok: { from: ok, type: boolean }
  pic: { from: pic, type: blob, nullable: true }
  meta: { from: meta, type: json, nullable: true }
views: { timeline: [ts] }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

    fn row(pairs: Vec<(&str, Value)>) -> Row {
        let m: IndexMap<String, Value> =
            pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        Row {
            source_ref: "rowid:1".into(),
            node: Value::Map(m),
            key: None,
            index: None,
        }
    }

    #[test]
    fn zero_placeholder_time_keeps_its_raw_value() {
        let yaml = YAML.replace(
            "zone: { from: zone, type: string, nullable: true }",
            "zone: { from: zone, type: string, nullable: true }\n  seen: { from: seen, type: datetime, format: unix_ms, tz: utc, nullable: true }",
        );
        let d = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Int(1000)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(1)),
                ("seen", Value::Int(0)),
            ]),
        );
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.data["seen"], J::Null);
        // 0 in the source is not the same as NULL: the raw value stays traceable.
        assert_eq!(c.time_raw["seen"], J::from(0));
    }

    /// `tz: local` (ADR 0088 addendum, decision engine-F5): a zone-less value is kept as if UTC
    /// and the field is listed; a value with its own offset is not local.
    #[test]
    fn local_time_fields_are_marked() {
        let yaml = YAML.replace(
            "local: { from: lt, type: datetime, format: iso8601, tz: zone, nullable: true }",
            "local: { from: lt, type: datetime, format: iso8601, tz: local, nullable: true }",
        );
        let d = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let base = || {
            vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Int(1000)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(1)),
            ]
        };
        let mut r = base();
        r.push(("lt", Value::Text("2026-10-19T08:04:59".into())));
        let c = convert_row(&d, &row(r));
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.data["local"], J::String("2026-10-19T08:04:59Z".into()));
        assert_eq!(c.local_times, vec!["local".to_string()]);
        assert_eq!(c.local_times_text().as_deref(), Some("local"));
        // Its own offset wins: not local.
        let mut r = base();
        r.push(("lt", Value::Text("2026-10-19T08:04:59+02:00".into())));
        let c = convert_row(&d, &row(r));
        assert_eq!(c.data["local"], J::String("2026-10-19T06:04:59Z".into()));
        assert!(c.local_times.is_empty());
        assert_eq!(c.local_times_text(), None);
    }

    /// Decision engine-F8: an empty primary time falls back to the next timeline field with a
    /// value, and the field is recorded.
    #[test]
    fn ts_falls_back_to_next_timeline_field() {
        let yaml = YAML
            .replace(
                "ts: { from: ts, type: datetime, format: unix_ms, tz: utc }",
                "ts: { from: ts, type: datetime, format: unix_ms, tz: utc, nullable: true }\n  later: { from: later, type: datetime, format: unix_s, tz: utc, nullable: true }",
            )
            .replace("views: { timeline: [ts] }", "views: { timeline: [ts, local, later] }")
            .replace("tz: zone, nullable: true", "tz: utc, nullable: true");
        let d = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Null),
                ("n", Value::Int(1)),
                ("ok", Value::Int(1)),
                ("later", Value::Int(1_700_000_000)),
            ]),
        );
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.ts, Some(1_700_000_000_000_000_000));
        assert_eq!(c.ts_field.as_deref(), Some("later"));
        // The primary time present: no fallback, no field.
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Int(5_000)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(1)),
                ("later", Value::Int(1_700_000_000)),
            ]),
        );
        assert_eq!((c.ts, c.ts_field), (Some(5_000_000_000), None));
        // No time at all: undated.
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("n", Value::Int(1)),
                ("ok", Value::Int(1)),
            ]),
        );
        assert_eq!((c.ts, c.ts_field), (None, None));
    }

    /// Decision engine-F11: `raw: <column>` makes the untouched column the raw value.
    #[test]
    fn raw_column_is_the_raw_value() {
        let yaml = YAML.replace(
            "ts: { from: ts, type: datetime, format: unix_ms, tz: utc }",
            "ts: { from: ts, type: datetime, format: unix_ms, tz: utc, raw: ts_raw, magnitude: \"seconds before version 2, no schema signal\" }",
        )
        .replace("n: { from: n, type: integer }", "n: { from: n, type: integer, raw: n_raw }");
        let d = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Int(500_000)),
                ("ts_raw", Value::Int(500)),
                ("n", Value::Int(10)),
                ("n_raw", Value::Text("0x0a".into())),
                ("ok", Value::Int(1)),
            ]),
        );
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.ts, Some(500_000_000_000));
        assert_eq!(c.time_raw["ts"], J::from(500));
        assert_eq!(c.raw_values["n"], J::String("0x0a".into()));
        // Without the raw column the computed value stays the raw value.
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Int(500_000)),
                ("n", Value::Int(10)),
                ("ok", Value::Int(1)),
            ]),
        );
        assert_eq!(c.time_raw["ts"], J::from(500_000));
        assert!(c.raw_values.get("n").is_none());
    }

    #[test]
    fn zero_in_non_nullable_time_is_no_invented_date() {
        // `ts` is non-nullable and the primary time: a 0 must not become 1970-01-01 (Q6).
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Int(0)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(1)),
            ]),
        );
        assert_eq!(c.data["ts"], J::Null);
        assert_eq!(c.ts, None);
        assert_eq!(c.time_raw["ts"], J::from(0));
        assert_eq!(c.errors, vec![format!("ts: {ZERO_PLACEHOLDER}")]);
        // Exactly Unix 0 via a non-Unix epoch (Cocoa −978307200) is the same placeholder.
        let cocoa = YAML.replace("format: unix_ms", "format: apple_cocoa_s");
        let d = flown6_catalog::parse_yaml(&cocoa).expect("yaml");
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Text("1".into())),
                ("ts", Value::Int(-978_307_200)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(1)),
            ]),
        );
        assert_eq!((c.data["ts"].clone(), c.ts), (J::Null, None));
        assert_eq!(c.errors.len(), 1);
    }

    #[test]
    fn values_map_codes_and_keep_unknown() {
        let yaml = YAML.replace(
            "zone: { from: zone, type: string, nullable: true }",
            "zone: { from: zone, type: string, nullable: true }\n  dir: { from: dir, type: string, values: {1: outgoing, 2: incoming} }",
        );
        let d = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let mk = |dir: i64| {
            row(vec![
                ("id", Value::Int(1)),
                ("ts", Value::Int(1_792_504_992_000)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(0)),
                ("dir", Value::Int(dir)),
            ])
        };
        assert_eq!(
            convert_row(&d, &mk(2)).data["dir"],
            J::String("incoming".into())
        );
        assert_eq!(convert_row(&d, &mk(7)).data["dir"], J::String("7".into()));
        // The mapped code stays as raw value; an unmapped one equals `data` and is not repeated.
        assert_eq!(
            convert_row(&d, &mk(2)).raw_values_text().as_deref(),
            Some(r#"{"dir":2}"#)
        );
        assert_eq!(convert_row(&d, &mk(7)).raw_values_text(), None);
    }

    #[test]
    fn failed_conversions_keep_the_full_raw_value() {
        let yaml = YAML.replace(
            "zone: { from: zone, type: string, nullable: true }",
            "zone: { from: zone, type: string, nullable: true }\n  count: { from: count, type: integer, nullable: true }",
        );
        let d = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let long = "this is not a number but a rather long text".to_string();
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Int(1)),
                ("ts", Value::Int(1_792_504_992_000)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(0)),
                ("count", Value::Text(long.clone())),
            ]),
        );
        assert_eq!(c.data["count"], J::Null);
        assert!(
            c.error_text()
                .is_some_and(|e| e.contains("count") && !e.contains(&long))
        );
        assert_eq!(c.raw_values["count"], J::String(long));
        // Datetime fields keep their raw value in `time_raw` only.
        assert!(!c.raw_values.contains_key("ts"));
    }

    #[test]
    fn binary_as_hex_keeps_text_and_hexes_bytes() {
        let yaml = YAML.replace(
            "zone: { from: zone, type: string, nullable: true }",
            "zone: { from: zone, type: string, nullable: true }\n  secret: { from: secret, type: string, nullable: true, binary_as_hex: true }\n  plain: { from: plain, type: string, nullable: true }",
        );
        let d = flown6_catalog::parse_yaml(&yaml).expect("yaml");
        let base = || {
            vec![
                ("id", Value::Int(1)),
                ("ts", Value::Int(1_792_504_992_000)),
                ("n", Value::Int(1)),
                ("ok", Value::Int(0)),
            ]
        };
        let mut a = base();
        a.push(("secret", Value::Bytes(vec![0xff, 0x00, 0x1a])));
        a.push(("plain", Value::Bytes(b"geheim".to_vec())));
        let c = convert_row(&d, &row(a));
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.data["secret"], J::String("0xff001a".into()));
        assert_eq!(c.data["plain"], J::String("geheim".into()));
        let mut b = base();
        b.push(("secret", Value::Bytes(b"pass\0".to_vec())));
        b.push(("plain", Value::Bytes(vec![0xff])));
        let mut c3 = base();
        c3.push(("secret", Value::Bytes(vec![0x00, 0x01, 0x41])));
        assert_eq!(
            convert_row(&d, &row(c3)).data["secret"],
            J::String("0x000141".into())
        );
        let c = convert_row(&d, &row(b));
        assert_eq!(c.data["secret"], J::String("pass".into()));
        assert_eq!(c.errors.len(), 1, "{:?}", c.errors);
        assert!(c.errors[0].starts_with("plain:"), "{:?}", c.errors);
    }

    #[test]
    fn text_in_bytes_for_numbers_flags_and_times() {
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let r = row(vec![
            ("id", Value::Bytes(b"7".to_vec())),
            ("ts", Value::Bytes(b"1792504992000".to_vec())),
            ("n", Value::Bytes(b"443".to_vec())),
            ("ok", Value::Bytes(b"1".to_vec())),
        ]);
        let c = convert_row(&d, &r);
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.data["n"], J::from(443));
        assert_eq!(c.data["ok"], J::Bool(true));
        assert_eq!(c.data["ts"], J::String("2026-10-20T14:03:12Z".into()));
        let c = convert_row(
            &d,
            &row(vec![
                ("id", Value::Int(1)),
                ("ts", Value::Int(1)),
                ("n", Value::Bytes(vec![0xff, 0xfe])),
                ("ok", Value::Int(0)),
            ]),
        );
        assert!(
            c.errors.iter().any(|e| e.starts_with("n:")),
            "{:?}",
            c.errors
        );
    }

    #[test]
    fn times_outside_the_calendar_and_bad_offsets_are_errors() {
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let base = |ts: Value, zone: Value| {
            row(vec![
                ("id", Value::Int(1)),
                ("ts", ts),
                ("lt", Value::Text("2026-10-20T16:03:12".into())),
                ("zone", zone),
                ("n", Value::Int(1)),
                ("ok", Value::Int(0)),
            ])
        };
        let errs = |r: Row| convert_row(&d, &r).errors;
        assert!(errs(base(Value::Int(1), Value::Int(7200))).is_empty());
        assert!(errs(base(Value::Int(1), Value::Text("-3600".into()))).is_empty());
        // A plist date far outside the calendar (previously: year 292277026596 in `data`).
        let e = errs(base(Value::Date(i128::MAX / 2), Value::Int(0)));
        assert!(e.iter().any(|x| x.starts_with("ts:")), "{e:?}");
        // Offset in milliseconds instead of seconds, timestamp as offset, NaN.
        for zone in [
            Value::Int(7_200_000),
            Value::Int(i64::MIN),
            Value::Text("1792504992".into()),
            Value::Float(f64::NAN),
            Value::Float(1e30),
        ] {
            let c = convert_row(&d, &base(Value::Int(1), zone.clone()));
            assert!(
                c.errors.iter().any(|x| x.starts_with("local:")),
                "{zone:?}: {:?}",
                c.errors
            );
            assert_eq!(c.data["local"], J::Null);
        }
    }

    #[test]
    fn converts_types_and_reports_errors() {
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let r = row(vec![
            ("id", Value::Int(7)),
            ("ts", Value::Int(1_792_504_992_000)),
            ("lt", Value::Text("2026-10-20T16:03:12".into())),
            ("zone", Value::Text("+02:00".into())),
            ("n", Value::Text("12".into())),
            ("ok", Value::Int(1)),
            ("pic", Value::Bytes(vec![1, 2, 3])),
            ("meta", Value::Text("{\"a\":1}".into())),
        ]);
        let c = convert_row(&d, &r);
        assert!(c.errors.is_empty(), "{:?}", c.errors);
        assert_eq!(c.data["id"], J::String("7".into()));
        assert_eq!(c.data["ts"], J::String("2026-10-20T14:03:12Z".into()));
        assert_eq!(c.data["local"], J::String("2026-10-20T14:03:12Z".into()));
        assert_eq!(c.ts, Some(1_792_504_992_000_000_000));
        assert_eq!(c.data["n"], J::from(12));
        assert_eq!(c.data["ok"], J::Bool(true));
        assert_eq!(c.data["pic"]["len"], J::from(3));
        assert_eq!(c.data["meta"]["a"], J::from(1));
        assert_eq!(c.media.len(), 1);

        let bad = row(vec![
            ("id", Value::Null),
            ("ts", Value::Text("gestern".into())),
            ("n", Value::Text("x".into())),
            ("ok", Value::Text("vielleicht".into())),
        ]);
        let c = convert_row(&d, &bad);
        assert_eq!(c.errors.len(), 4, "{:?}", c.errors);
        assert!(c.error_text().is_some_and(|e| e.contains("NULL")));
    }

    /// Zero means "not set" in every form a number can have: also as text and from protobuf.
    #[test]
    fn zero_times_are_empty_in_every_form() {
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let ts = |v: Value| {
            let c = convert_row(&d, &row(vec![("id", Value::Int(7)), ("ts", v)]));
            c.data.get("ts").cloned().unwrap_or(J::Null)
        };
        for v in [
            Value::Int(0),
            Value::Text("0".into()),
            Value::Text("0.0".into()),
            Value::Proto(Proto::Varint(0)),
            Value::Proto(Proto::I64(0)),
            Value::Proto(Proto::I32(0)),
        ] {
            assert_eq!(ts(v.clone()), J::Null, "{v:?}");
        }
        assert_eq!(
            ts(Value::Proto(Proto::Varint(1_792_504_992_000))),
            J::String("2026-10-20T14:03:12Z".into())
        );
    }
}
