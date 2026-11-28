//! Protobuf without a schema: read and write the wire format.
//!
//! The wire format is ambiguous (text or nested message, float or integer). The decoder does not
//! decide this but keeps both readings; the path and the field's `type` in the description file
//! choose (`convert.rs`). Rules: `docs/description-format.md`.

use crate::value::Value;
use flown6_catalog::{Decode, DecodeSteps};
use indexmap::IndexMap;

/// Deeper nesting stays a length field without a message.
const MAX_DEPTH: usize = 32;

/// A value in the wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire<'a> {
    Varint(u64),
    I64(u64),
    Len(&'a [u8]),
    I32(u32),
}

/// A decoded protobuf value; both readings are kept.
#[derive(Debug, Clone, PartialEq)]
pub enum Proto {
    Varint(u64),
    I64(u64),
    I32(u32),
    /// `fields` is set if `bytes` can be read as a message: field number → value,
    /// repeated fields as [`Value::List`].
    Len {
        bytes: Vec<u8>,
        fields: Option<IndexMap<String, Value>>,
    },
}

fn read_varint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    for i in 0..10 {
        let b = *data.get(*pos)?;
        *pos += 1;
        // The tenth byte may only carry the top bit of the value (bit 63).
        if i == 9 && b > 1 {
            return None;
        }
        out |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some(out);
        }
    }
    None
}

/// Reads all fields of a message in file order; `None` if `data` is not a message.
/// Groups (wire types 3 and 4, removed in proto3) count as not a message.
pub fn parse_fields(data: &[u8]) -> Option<Vec<(u32, Wire<'_>)>> {
    let mut pos = 0;
    let mut out = Vec::new();
    while pos < data.len() {
        let tag = read_varint(data, &mut pos)?;
        let number = u32::try_from(tag >> 3).ok().filter(|n| *n != 0)?;
        let wire = match tag & 7 {
            0 => Wire::Varint(read_varint(data, &mut pos)?),
            1 => {
                let b: [u8; 8] = data.get(pos..pos + 8)?.try_into().ok()?;
                pos += 8;
                Wire::I64(u64::from_le_bytes(b))
            }
            2 => {
                let len = usize::try_from(read_varint(data, &mut pos)?).ok()?;
                let end = pos.checked_add(len)?;
                let b = data.get(pos..end)?;
                pos = end;
                Wire::Len(b)
            }
            5 => {
                let b: [u8; 4] = data.get(pos..pos + 4)?.try_into().ok()?;
                pos += 4;
                Wire::I32(u32::from_le_bytes(b))
            }
            _ => return None,
        };
        out.push((number, wire));
    }
    Some(out)
}

fn write_varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v & 0x7f) as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Writes a field in the wire format (for fixtures).
pub fn write_field(number: u32, wire: Wire<'_>, out: &mut Vec<u8>) {
    let ty = match wire {
        Wire::Varint(_) => 0,
        Wire::I64(_) => 1,
        Wire::Len(_) => 2,
        Wire::I32(_) => 5,
    };
    write_varint(u64::from(number) << 3 | ty, out);
    match wire {
        Wire::Varint(v) => write_varint(v, out),
        Wire::I64(v) => out.extend(v.to_le_bytes()),
        Wire::Len(b) => {
            write_varint(b.len() as u64, out);
            out.extend(b);
        }
        Wire::I32(v) => out.extend(v.to_le_bytes()),
    }
}

/// Readable text: valid UTF-8 without control characters except newline and tab.
pub fn printable(b: &[u8]) -> Option<&str> {
    std::str::from_utf8(b)
        .ok()
        .filter(|s| !s.chars().any(|c| c.is_control() && !"\n\r\t".contains(c)))
}

fn message(data: &[u8], depth: usize) -> Option<IndexMap<String, Value>> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let mut out: IndexMap<String, Value> = IndexMap::new();
    for (number, wire) in parse_fields(data)? {
        let v = Value::Proto(match wire {
            Wire::Varint(v) => Proto::Varint(v),
            Wire::I64(v) => Proto::I64(v),
            Wire::I32(v) => Proto::I32(v),
            Wire::Len(b) => Proto::Len {
                bytes: b.to_vec(),
                fields: message(b, depth + 1),
            },
        });
        match out.entry(number.to_string()) {
            indexmap::map::Entry::Vacant(e) => {
                e.insert(v);
            }
            indexmap::map::Entry::Occupied(mut e) => match e.get_mut() {
                Value::List(l) => l.push(v),
                single => {
                    let first = std::mem::replace(single, Value::Null);
                    *single = Value::List(vec![first, v]);
                }
            },
        }
    }
    Some(out)
}

/// Decodes bytes. Whatever is not a message stays a length field without `fields`.
pub fn decode(data: &[u8]) -> Proto {
    Proto::Len {
        bytes: data.to_vec(),
        fields: message(data, 0),
    }
}

/// Applies `source.decode` to a row, in the given order. A key is a column or a path into an
/// already decoded value (`payload.8`, `blob.intent.backingStore`), so protobuf and plist can be
/// chained. Already decoded values stay as they are; whatever cannot be decoded stays bytes
/// (visible in the field `<column>_raw`).
pub fn apply_decode(decode_map: &IndexMap<String, DecodeSteps>, node: &mut Value) {
    for (path, steps) in decode_map {
        for how in steps.steps() {
            if !path.contains('.') {
                if let Value::Map(m) = node
                    && let Some(v) = m.get_mut(path)
                {
                    decode_in_place(v, *how);
                }
                continue;
            }
            if let Ok(p) = crate::value::parse_path(path) {
                decode_at(node, &p, *how);
            }
        }
    }
}

fn decode_at(v: &mut Value, steps: &[crate::value::Step], how: Decode) {
    use crate::value::Step;
    let Some((first, rest)) = steps.split_first() else {
        decode_in_place(v, how);
        return;
    };
    match (first, v) {
        (Step::Key(k), Value::Map(m)) => {
            if let Some(x) = m.get_mut(k) {
                decode_at(x, rest, how);
            }
        }
        (
            Step::Key(k),
            Value::Proto(Proto::Len {
                fields: Some(f), ..
            }),
        ) => {
            if let Some(x) = f.get_mut(k) {
                // Repeated field: decode every occurrence.
                if let Value::List(l) = x {
                    for e in l {
                        decode_at(e, rest, how);
                    }
                } else {
                    decode_at(x, rest, how);
                }
            }
        }
        (Step::Index(i), Value::List(l)) => {
            if let Some(x) = l.get_mut(*i) {
                decode_at(x, rest, how);
            }
        }
        (Step::AllItems, Value::List(l)) => {
            for x in l {
                decode_at(x, rest, how);
            }
        }
        (Step::AllValues, Value::Map(m)) => {
            for x in m.values_mut() {
                decode_at(x, rest, how);
            }
        }
        _ => {}
    }
}

/// Maximum size of a decompressed value (zlib/gzip); larger ones stay compressed.
const MAX_INFLATED: u64 = 256 << 20;

fn inflate(r: impl std::io::Read) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    let mut lim = r.take(MAX_INFLATED + 1);
    lim.read_to_end(&mut out).ok()?;
    (out.len() as u64 <= MAX_INFLATED).then_some(out)
}

/// Readable UTF-16LE strings (even offsets, NUL-terminated or at the end, at least 4 characters
/// from the printable Latin/general range up to U+2FFF): paths, URLs, MIME types in binary
/// structures (e.g. WebCache downloads). Remnants of other data with higher code points are dropped.
pub(crate) fn utf16_strings(b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    let ok = |u: u16| (0x20..=0x7E).contains(&u) || (0xA0..=0x2FFF).contains(&u);
    for c in b.as_chunks::<2>().0 {
        let u = u16::from_le_bytes(*c);
        if ok(u) {
            cur.push(u);
            continue;
        }
        if u == 0 && cur.len() >= 4 {
            out.push(String::from_utf16_lossy(&cur));
        }
        cur.clear();
    }
    if cur.len() >= 4 {
        out.push(String::from_utf16_lossy(&cur));
    }
    out
}

fn decode_in_place(v: &mut Value, how: Decode) {
    if how == Decode::Rot13 {
        if let Value::Text(t) = &*v {
            *v = Value::Text(
                t.chars()
                    .map(|c| match c {
                        'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
                        'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
                        c => c,
                    })
                    .collect(),
            );
        }
        return;
    }
    if how == Decode::Base64 {
        if let Value::Text(t) = &*v {
            use base64::Engine as _;
            let clean: String = t.chars().filter(|c| !c.is_whitespace()).collect();
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(clean.as_bytes())
                .or_else(|_| {
                    base64::engine::general_purpose::STANDARD_NO_PAD
                        .decode(clean.trim_end_matches('=').as_bytes())
                })
                .or_else(|_| {
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(clean.trim_end_matches('=').as_bytes())
                });
            if let Ok(b) = decoded {
                *v = Value::Bytes(b);
            }
        }
        return;
    }
    if how == Decode::Utf16le {
        if let Value::Bytes(b) = &*v {
            let units: Vec<u16> = b
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            *v = Value::Text(
                String::from_utf16_lossy(&units)
                    .trim_end_matches('\0')
                    .to_string(),
            );
        }
        return;
    }
    if matches!(how, Decode::Url | Decode::Html) {
        if let Value::Text(t) = &*v {
            *v = Value::Text(match how {
                Decode::Url => crate::textcodec::url_decode(t),
                _ => crate::textcodec::html_unescape(t),
            });
        }
        return;
    }
    let text_bytes;
    let bytes = match &*v {
        Value::Bytes(b) => b,
        Value::Proto(Proto::Len { bytes, .. }) => bytes,
        Value::Text(t) if how == Decode::Json => {
            text_bytes = t.as_bytes().to_vec();
            &text_bytes
        }
        _ => return,
    };
    match how {
        Decode::Json => {
            if let Ok(j) = serde_json::from_slice::<serde_json::Value>(bytes) {
                *v = Value::from_json(&j);
            }
        }
        Decode::Zlib => {
            // A leading marker byte (e.g. 0x00) is common; zlib starts with 0x78.
            let start = usize::from(bytes.first() != Some(&0x78) && bytes.get(1) == Some(&0x78));
            if let Some(out) = inflate(flate2::read::ZlibDecoder::new(&bytes[start..])) {
                *v = Value::Bytes(out);
            }
        }
        Decode::Gzip => {
            if bytes.starts_with(&[0x1f, 0x8b])
                && let Some(out) = inflate(flate2::read::MultiGzDecoder::new(&bytes[..]))
            {
                *v = Value::Bytes(out);
            }
        }
        Decode::Protobuf => {
            if !matches!(v, Value::Proto(_))
                || matches!(v, Value::Proto(Proto::Len { fields: None, .. }))
            {
                *v = Value::Proto(decode(bytes));
            }
        }
        Decode::Url | Decode::Html | Decode::Rot13 | Decode::Base64 | Decode::Utf16le => {}
        Decode::Mdplist => {
            if let Some(t) = crate::mdplist::decode(bytes) {
                *v = t;
            }
        }
        Decode::Cbor => {
            if let Some(t) = crate::cbor::decode(bytes) {
                *v = t;
            }
        }
        Decode::Typedstream => {
            if let Some(t) = crate::typedstream::text(bytes) {
                *v = Value::Text(t);
            }
        }
        Decode::Utf16Strings => {
            let all = utf16_strings(bytes);
            let last: Vec<Value> = all.iter().rev().cloned().map(Value::Text).collect();
            let mut m = indexmap::IndexMap::new();
            m.insert(
                "all".to_string(),
                Value::List(all.into_iter().map(Value::Text).collect()),
            );
            m.insert("last".to_string(), Value::List(last));
            *v = Value::Map(m);
        }
        Decode::Plist => {
            let Ok(mut tree) = crate::extract::plist::parse_plist(bytes) else {
                return;
            };
            // Embedded plist as data (NSData in the archive, e.g. INInteraction on iOS 18):
            // resolve it too, at most a few levels deep.
            for _ in 0..4 {
                match &tree {
                    Value::Bytes(b) if b.starts_with(b"bplist00") => {
                        match crate::extract::plist::parse_plist(b) {
                            Ok(t) => tree = t,
                            Err(_) => break,
                        }
                    }
                    _ => break,
                }
            }
            *v = tree;
        }
    }
}

impl Proto {
    /// The tree for humans and raw data: field numbers as keys, 8- and 4-byte values in both
    /// readings, length fields as text, message or bytes (in this order).
    pub fn to_plain(&self) -> Value {
        let both = |int: Value, float: f64, ni: &str, nf: &str| {
            let mut m = IndexMap::new();
            m.insert(ni.to_string(), int);
            m.insert(
                nf.to_string(),
                if float.is_finite() {
                    Value::Float(float)
                } else {
                    Value::Null
                },
            );
            Value::Map(m)
        };
        match self {
            Proto::Varint(v) => Value::Int(*v as i64),
            Proto::I64(v) => both(Value::Int(*v as i64), f64::from_bits(*v), "i64", "f64"),
            Proto::I32(v) => both(
                Value::Int(i64::from(*v as i32)),
                f64::from(f32::from_bits(*v)),
                "i32",
                "f32",
            ),
            Proto::Len { bytes, fields } => match (printable(bytes), fields) {
                (Some(s), _) => Value::Text(s.to_string()),
                (None, Some(f)) => {
                    Value::Map(f.iter().map(|(k, x)| (k.clone(), plain_value(x))).collect())
                }
                (None, None) => Value::Bytes(bytes.clone()),
            },
        }
    }
}

/// At most this many bytes of a non-decodable length field appear as hex in the JSON; anything
/// beyond is marked with `hex_truncated` (length and hash apply to the whole).
pub const MAX_HEX_BYTES: usize = 64 * 1024;

impl Proto {
    /// JSON of the tree like [`Proto::to_plain`], but length fields that are neither text nor
    /// message keep their content as hex (ADR 0010: nothing is silently lost).
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Proto::Len {
                bytes,
                fields: None,
            } if printable(bytes).is_none() => undecoded_json(bytes),
            Proto::Len {
                bytes,
                fields: Some(f),
            } if printable(bytes).is_none() => serde_json::Value::Object(
                f.iter().map(|(k, x)| (k.clone(), json_value(x))).collect(),
            ),
            other => other.to_plain().to_json(),
        }
    }
}

fn json_value(v: &Value) -> serde_json::Value {
    match v {
        Value::Proto(p) => p.to_json(),
        Value::List(l) => serde_json::Value::Array(l.iter().map(json_value).collect()),
        other => other.to_json(),
    }
}

/// `{"len","sha256","hex"}` (+ `hex_truncated` if longer than [`MAX_HEX_BYTES`]).
fn undecoded_json(b: &[u8]) -> serde_json::Value {
    let mut j = crate::value::blob_json(b);
    if let serde_json::Value::Object(m) = &mut j {
        m.insert(
            "hex".into(),
            serde_json::Value::String(flown6_catalog::hex(&b[..b.len().min(MAX_HEX_BYTES)])),
        );
        if b.len() > MAX_HEX_BYTES {
            m.insert("hex_truncated".into(), serde_json::Value::Bool(true));
        }
    }
    j
}

fn plain_value(v: &Value) -> Value {
    match v {
        Value::Proto(p) => p.to_plain(),
        Value::List(l) => Value::List(l.iter().map(plain_value).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {

    fn len_field(n: u8, data: &[u8]) -> Vec<u8> {
        let mut v = vec![(n << 3) | 2, data.len() as u8];
        v.extend_from_slice(data);
        v
    }

    #[test]
    fn utf16_strings_from_binary() {
        let mut b = vec![0x8c, 0x00, 0x0b, 0x00, 0x2c, 0x29, 0xd1, 0x53];
        for t in [
            "http://example.org/",
            "application/pdf",
            "C:\\Users\\q\\Downloads\\a.pdf",
        ] {
            for u in t.encode_utf16() {
                b.extend(u.to_le_bytes());
            }
            b.extend([0, 0]);
        }
        let s = utf16_strings(&b);
        assert_eq!(
            s,
            vec![
                "http://example.org/",
                "application/pdf",
                "C:\\Users\\q\\Downloads\\a.pdf"
            ]
        );
    }

    #[test]
    fn decode_chains_protobuf_plist_protobuf() {
        // Payload: field 1 = text, field 8 = binary plist { name: "Orla", backing: <Protobuf { 1: "hallo" }> }
        let inner = len_field(1, b"hallo");
        let mut dict = plist::Dictionary::new();
        dict.insert("name".into(), plist::Value::String("Orla".into()));
        dict.insert("backing".into(), plist::Value::Data(inner));
        let mut bp = Vec::new();
        plist::Value::Dictionary(dict)
            .to_writer_binary(&mut bp)
            .expect("plist");
        assert!(bp.len() < 128);
        let mut payload = len_field(1, b"x");
        payload.extend(len_field(8, &bp));
        let mut node = Value::Map(IndexMap::from([(
            "payload".to_string(),
            Value::Bytes(payload),
        )]));
        let one = DecodeSteps::One;
        let decode: IndexMap<String, DecodeSteps> = IndexMap::from([
            ("payload".to_string(), one(Decode::Protobuf)),
            ("payload.8".to_string(), one(Decode::Plist)),
            ("payload.8.backing".to_string(), one(Decode::Protobuf)),
            ("payload.9".to_string(), one(Decode::Plist)),
        ]);
        apply_decode(&decode, &mut node);
        let get = |p: &str| crate::value::lookup(&node, None, None, p);
        assert_eq!(get("payload.8.name"), Some(Value::Text("Orla".into())));
        let Some(Value::Proto(Proto::Len { bytes, .. })) = get("payload.8.backing.1") else {
            panic!("{:?}", get("payload.8.backing.1"));
        };
        assert_eq!(bytes, b"hallo");
        // plist whose root is again a plist as data (NSData in the archive)
        let mut inner_dict = plist::Dictionary::new();
        inner_dict.insert("text".into(), plist::Value::String("innen".into()));
        let mut inner = Vec::new();
        plist::Value::Dictionary(inner_dict)
            .to_writer_binary(&mut inner)
            .expect("plist");
        let mut outer = Vec::new();
        plist::Value::Data(inner)
            .to_writer_binary(&mut outer)
            .expect("plist");
        let mut wrapped = Value::Map(IndexMap::from([("w".to_string(), Value::Bytes(outer))]));
        apply_decode(
            &IndexMap::from([("w".to_string(), one(Decode::Plist))]),
            &mut wrapped,
        );
        assert_eq!(
            crate::value::lookup(&wrapped, None, None, "w.text"),
            Some(Value::Text("innen".into()))
        );
        // Not a plist: stays as it was
        let mut bad = Value::Map(IndexMap::from([(
            "c".to_string(),
            Value::Bytes(b"kein plist".to_vec()),
        )]));
        apply_decode(
            &IndexMap::from([("c".to_string(), one(Decode::Plist))]),
            &mut bad,
        );
        assert_eq!(
            crate::value::lookup(&bad, None, None, "c"),
            Some(Value::Bytes(b"kein plist".to_vec()))
        );
        // Chain on the same value: marker byte + zlib, protobuf inside; JSON from text
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut z, &len_field(1, b"gepackt")).expect("zlib");
        let mut zipped = vec![0u8];
        zipped.extend(z.finish().expect("zlib"));
        let mut row = Value::Map(IndexMap::from([
            ("z".to_string(), Value::Bytes(zipped)),
            ("j".to_string(), Value::Text("{\"a\": {\"b\": 7}}".into())),
        ]));
        apply_decode(
            &IndexMap::from([
                (
                    "z".to_string(),
                    DecodeSteps::Many(vec![Decode::Zlib, Decode::Protobuf]),
                ),
                ("j".to_string(), one(Decode::Json)),
            ]),
            &mut row,
        );
        let Some(Value::Proto(Proto::Len { bytes, .. })) =
            crate::value::lookup(&row, None, None, "z.1")
        else {
            panic!("zlib+protobuf");
        };
        assert_eq!(bytes, b"gepackt");
        assert_eq!(
            crate::value::lookup(&row, None, None, "j.a.b"),
            Some(Value::Int(7))
        );
    }

    use super::*;

    fn sample() -> Vec<u8> {
        let mut inner = Vec::new();
        write_field(1, Wire::I64(812_000_000.5f64.to_bits()), &mut inner);
        let mut msg = Vec::new();
        write_field(6, Wire::Len(b"com.example.app"), &mut msg);
        write_field(4, Wire::Len(&inner), &mut msg);
        write_field(3, Wire::Varint(7), &mut msg);
        write_field(3, Wire::Varint(8), &mut msg);
        write_field(9, Wire::I32(1.5f32.to_bits()), &mut msg);
        msg
    }

    #[test]
    fn corrupt_messages_do_not_panic() {
        for m in crate::value::corrupt_variants(&sample(), 3000) {
            let p = decode(&m);
            let _ = p.to_json();
            let _ = p.to_plain();
        }
    }

    #[test]
    fn keeps_both_readings_and_field_order() {
        let Proto::Len {
            fields: Some(f), ..
        } = decode(&sample())
        else {
            panic!("not a message");
        };
        assert_eq!(f.keys().collect::<Vec<_>>(), ["6", "4", "3", "9"]);
        assert!(
            matches!(&f["6"], Value::Proto(Proto::Len { bytes, .. }) if bytes == b"com.example.app")
        );
        assert!(matches!(
            &f["4"],
            Value::Proto(Proto::Len {
                fields: Some(_),
                ..
            })
        ));
        assert_eq!(
            f["3"],
            Value::List(vec![
                Value::Proto(Proto::Varint(7)),
                Value::Proto(Proto::Varint(8))
            ])
        );
    }

    #[test]
    fn plain_tree_shows_text_messages_and_both_number_readings() {
        let j = decode(&sample()).to_plain().to_json();
        assert_eq!(j["6"], "com.example.app");
        assert_eq!(j["4"]["1"]["f64"], 812_000_000.5);
        assert_eq!(j["3"], serde_json::json!([7, 8]));
        assert_eq!(j["9"]["f32"], 1.5);
    }

    #[test]
    fn rejects_what_is_no_message() {
        for bad in [
            &b"\x0a\x05ab"[..],                                  // length beyond the end
            b"\x00\x01",                                         // field number 0
            b"\x0b",                                             // group
            b"\x08\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\x01", // varint too long
            b"\x09\x01\x02",                                     // 8-byte value truncated
        ] {
            assert_eq!(parse_fields(bad), None, "{bad:?}");
        }
        assert_eq!(decode(b"\xff").to_plain(), Value::Bytes(vec![0xff]));
    }

    #[test]
    fn undecodable_bytes_keep_their_content_in_json() {
        let mut msg = Vec::new();
        write_field(2, Wire::Len(b"\xff\x00\x01"), &mut msg);
        let j = decode(&msg).to_json();
        assert_eq!(j["2"]["len"], 3);
        assert_eq!(j["2"]["hex"], "ff0001");
        assert!(j["2"].get("hex_truncated").is_none());
        let top = decode(b"\xff\xfe").to_json();
        assert_eq!(top["hex"], "fffe");
        let big = vec![0xffu8; MAX_HEX_BYTES + 1];
        let j = decode(&big).to_json();
        assert_eq!(j["hex"].as_str().map(str::len), Some(MAX_HEX_BYTES * 2));
        assert_eq!(j["hex_truncated"], true);
        assert_eq!(j["len"], MAX_HEX_BYTES + 1);
    }

    #[test]
    fn depth_is_limited() {
        let mut m = Vec::new();
        for _ in 0..200 {
            let mut outer = Vec::new();
            write_field(1, Wire::Len(&m), &mut outer);
            m = outer;
        }
        // Must not overflow; the depth ends as a length field.
        let _ = decode(&m).to_plain();
    }

    #[test]
    fn roundtrips_negative_varint() {
        let mut m = Vec::new();
        write_field(1, Wire::Varint(-5i64 as u64), &mut m);
        assert_eq!(
            parse_fields(&m),
            Some(vec![(1, Wire::Varint(-5i64 as u64))])
        );
    }
}
