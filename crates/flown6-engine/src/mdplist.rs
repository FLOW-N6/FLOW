//! MDPlist ("DEBA", magic `DE BA 00 01`): Apple's binary serialization of Spotlight attributes
//! (`CSSearchableItemAttributeSet`), e.g. in CoreSpotlight `skg_archive` files. Decode step
//! `mdplist`. Format knowledge from mdplistlib (MIT, J. Hyla, commit a2a7a73), reimplemented here.
//!
//! Header (little-endian): 6 u32 end of the key table, 10 u32 start of the key table
//! (0 = none), 14 u32 offset of the root, 18 u8 type of the root. Key table: entries
//! `u16 length, UTF-8, NUL`; a key is referenced by its offset from the start of the table.
//! Values (type byte + u32 field): `F0` list, `F1` dictionary, `F4` UTF-8 (length incl. NUL), `F5`
//! text with BOM detection, `F6` bytes, `F7` CFString, `13` date (f64 Cocoa seconds), `23` i64,
//! `33` f64 – all via an offset; inline: `E0` null, `E1` boolean, `E2` u32, `E3` f32.
//! List/dictionary at `off`: u32 length (end = off + length + 4), u16 count, u32 data length
//! (footer from off + data length); list: 5 bytes each (u32 field, u8 type); dictionary: u16 n,
//! then (n + 1) u16 counters, then 9 bytes each (u32 key, u32 field, u8 type).

use crate::bytes::{le16 as u16_at, le32 as u32_at, le64 as u64_at};
use crate::value::Value;
use indexmap::IndexMap;
use std::collections::HashMap;

const MAX_DEPTH: usize = 64;

struct Doc<'a> {
    b: &'a [u8],
    keys: HashMap<u32, String>,
    /// Remaining values that may still be read. Offsets may point to the same value several
    /// times; without a limit a few bytes could span a tree with 2^64 nodes
    /// (every level refers several times to the next).
    budget: std::cell::Cell<usize>,
    /// Remaining bytes of text and data that may still be copied (a large value
    /// referenced a thousand times).
    byte_budget: std::cell::Cell<usize>,
}

impl Doc<'_> {
    fn bytes(&self, o: usize, n: usize) -> Option<&[u8]> {
        self.byte_budget.set(self.byte_budget.get().checked_sub(n)?);
        self.b.get(o..o.checked_add(n)?)
    }

    fn value(&self, field: u32, ty: u8, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.budget.set(self.budget.get().checked_sub(1)?);
        let o = field as usize;
        Some(match ty {
            0xE0 => Value::Null,
            0xE1 => Value::Bool(field != 0),
            0xE2 => Value::Int(i64::from(field)),
            0xE3 => Value::Float(f64::from(f32::from_bits(field))),
            0xF0 => {
                let len = u32_at(self.b, o)? as usize;
                let n = u16_at(self.b, o + 4)? as usize;
                let data_len = u32_at(self.b, o + 6)? as usize;
                let foot = o.checked_add(data_len)?;
                if foot + n * 5 > o + len + 4 {
                    return None;
                }
                let mut l = Vec::with_capacity(n);
                for i in 0..n {
                    let at = foot + i * 5;
                    l.push(self.value(u32_at(self.b, at)?, *self.b.get(at + 4)?, depth + 1)?);
                }
                Value::List(l)
            }
            0xF1 => {
                let len = u32_at(self.b, o)? as usize;
                let n = u16_at(self.b, o + 4)? as usize;
                let data_len = u32_at(self.b, o + 6)? as usize;
                let counters = u16_at(self.b, o + 10)? as usize + 1;
                let foot = o.checked_add(data_len)? + counters * 2;
                if foot + n * 9 > o + len + 4 {
                    return None;
                }
                let mut m = IndexMap::new();
                for i in 0..n {
                    let at = foot + i * 9;
                    let key = self.keys.get(&u32_at(self.b, at)?)?.clone();
                    let v = self.value(u32_at(self.b, at + 4)?, *self.b.get(at + 8)?, depth + 1)?;
                    m.insert(key, v);
                }
                Value::Map(m)
            }
            0xF4 => {
                let n = u32_at(self.b, o)? as usize;
                let s = self.bytes(o + 4, n.saturating_sub(1))?;
                Value::Text(String::from_utf8_lossy(s).into_owned())
            }
            0xF5 => {
                let n = u32_at(self.b, o)? as usize;
                Value::Text(text_with_bom(self.bytes(o + 4, n)?))
            }
            0xF6 => {
                let n = u32_at(self.b, o)? as usize;
                Value::Bytes(self.bytes(o + 4, n)?.to_vec())
            }
            0xF7 => {
                let n = u32_at(self.b, o + 8)? as usize;
                let s = self.bytes(o + 12, n)?;
                Value::Text(
                    String::from_utf8_lossy(s)
                        .trim_end_matches('\0')
                        .to_string(),
                )
            }
            0x13 => {
                let s = f64::from_bits(u64_at(self.b, o)?);
                if !s.is_finite() {
                    return Some(Value::Null);
                }
                // Outside year 1..9999 it is not a point in time: the number stays.
                crate::time::cocoa_date_ns(s, false).map_or(Value::Float(s), Value::Date)
            }
            0x23 => Value::Int(u64_at(self.b, o)? as i64),
            0x33 => Value::Float(f64::from_bits(u64_at(self.b, o)?)),
            // Unknown type: the value is missing, the rest stays readable.
            _ => Value::Null,
        })
    }
}

fn text_with_bom(s: &[u8]) -> String {
    let utf16 = |b: &[u8], le: bool| {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if le {
                    u16::from_le_bytes(*c)
                } else {
                    u16::from_be_bytes(*c)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match s {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, true),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, false),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(s).into_owned(),
    }
}

/// Decodes an MDPlist; `None` if magic or structure do not fit.
pub fn decode(b: &[u8]) -> Option<Value> {
    if !b.starts_with(&[0xDE, 0xBA, 0x00, 0x01]) {
        return None;
    }
    let end_keys = (u32_at(b, 6)? as usize).min(b.len());
    let start_keys = u32_at(b, 10)? as usize;
    let mut keys = HashMap::new();
    if start_keys > 0 {
        let mut p = start_keys;
        while p + 2 <= end_keys {
            let n = u16_at(b, p)? as usize;
            let s = b.get(p + 2..p + 2 + n)?;
            keys.insert(
                (p - start_keys) as u32,
                String::from_utf8_lossy(s).into_owned(),
            );
            p += 2 + n + 1;
        }
    }
    // Every reference occupies at least 5 bytes in a list or dictionary: no real file has more
    // values than bytes.
    let doc = Doc {
        b,
        keys,
        budget: std::cell::Cell::new(b.len()),
        byte_budget: std::cell::Cell::new(b.len().saturating_mul(16).max(64 << 20)),
    };
    doc.value(u32_at(b, 14)?, *b.get(18)?, 0)
}

/// Counterpart for fixtures and tests: a dictionary of text, integer and date values
/// (date as Cocoa seconds) and text lists.
pub enum Enc<'a> {
    Text(&'a str),
    Int(i64),
    Date(f64),
    List(Vec<&'a str>),
}

pub fn encode_dict(entries: &[(&str, Enc<'_>)]) -> Vec<u8> {
    let mut b = vec![0xDE, 0xBA, 0x00, 0x01];
    b.extend([0u8; 25]); // header up to offset 29
    let text = |b: &mut Vec<u8>, s: &str| -> u32 {
        let o = b.len() as u32;
        b.extend(((s.len() + 1) as u32).to_le_bytes());
        b.extend(s.as_bytes());
        b.push(0);
        o
    };
    // Values first, the dictionary after them.
    let mut trailer: Vec<(usize, u32, u8)> = Vec::new();
    for (i, (_, v)) in entries.iter().enumerate() {
        let (field, ty) = match v {
            Enc::Text(s) => (text(&mut b, s), 0xF4),
            Enc::Int(n) => {
                let o = b.len() as u32;
                b.extend(n.to_le_bytes());
                (o, 0x23)
            }
            Enc::Date(s) => {
                let o = b.len() as u32;
                b.extend(s.to_bits().to_le_bytes());
                (o, 0x13)
            }
            Enc::List(items) => {
                let fields: Vec<u32> = items.iter().map(|s| text(&mut b, s)).collect();
                let o = b.len();
                let data_len = 10u32;
                let len = data_len + 5 * fields.len() as u32 - 4;
                b.extend(len.to_le_bytes());
                b.extend((fields.len() as u16).to_le_bytes());
                b.extend(data_len.to_le_bytes());
                for f in fields {
                    b.extend(f.to_le_bytes());
                    b.push(0xF4);
                }
                (o as u32, 0xF0)
            }
        };
        trailer.push((i, field, ty));
    }
    let root = b.len();
    let data_len = 12u32;
    let len = data_len + 2 + 9 * entries.len() as u32 - 4;
    b.extend(len.to_le_bytes());
    b.extend((entries.len() as u16).to_le_bytes());
    b.extend(data_len.to_le_bytes());
    b.extend(0u16.to_le_bytes()); // one counter
    b.extend(0u16.to_le_bytes());
    // Key table: compute offsets in advance.
    let mut key_off = Vec::new();
    let mut k = 0u32;
    for (name, _) in entries {
        key_off.push(k);
        k += 2 + name.len() as u32 + 1;
    }
    for (i, field, ty) in &trailer {
        b.extend(key_off[*i].to_le_bytes());
        b.extend(field.to_le_bytes());
        b.push(*ty);
    }
    let start_keys = b.len() as u32;
    for (name, _) in entries {
        b.extend((name.len() as u16).to_le_bytes());
        b.extend(name.as_bytes());
        b.push(0);
    }
    let end = b.len() as u32;
    b[6..10].copy_from_slice(&end.to_le_bytes());
    b[10..14].copy_from_slice(&start_keys.to_le_bytes());
    b[14..18].copy_from_slice(&(root as u32).to_le_bytes());
    b[18] = 0xF1;
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let b = encode_dict(&[
            ("kMDItemTitle", Enc::Text("Wanderung")),
            ("kMDItemAuthors", Enc::List(vec!["Lumo Kiesel", "Nora"])),
            ("_kMDItemOID", Enc::Int(-7)),
            ("kMDItemContentCreationDate", Enc::Date(786_000_000.5)),
        ]);
        let Some(Value::Map(m)) = decode(&b) else {
            panic!("decode");
        };
        assert_eq!(m["kMDItemTitle"], Value::Text("Wanderung".into()));
        assert_eq!(
            m["kMDItemAuthors"],
            Value::List(vec![
                Value::Text("Lumo Kiesel".into()),
                Value::Text("Nora".into())
            ])
        );
        assert_eq!(m["_kMDItemOID"], Value::Int(-7));
        assert_eq!(
            m["kMDItemContentCreationDate"],
            Value::Date(((786_000_000.5 + crate::time::COCOA_OFFSET_S as f64) * 1e9) as i128)
        );
        assert_eq!(decode(b"bplist00"), None);
    }

    /// List at its offset: `n` entries (field, type).
    fn list(b: &mut Vec<u8>, entries: &[(u32, u8)]) -> u32 {
        let o = b.len() as u32;
        b.extend((6 + 5 * entries.len() as u32).to_le_bytes());
        b.extend((entries.len() as u16).to_le_bytes());
        b.extend(10u32.to_le_bytes());
        for (field, ty) in entries {
            b.extend(field.to_le_bytes());
            b.push(*ty);
        }
        o
    }

    fn with_root(mut b: Vec<u8>, root: u32) -> Vec<u8> {
        let end = b.len() as u32;
        b[6..10].copy_from_slice(&end.to_le_bytes());
        b[14..18].copy_from_slice(&root.to_le_bytes());
        b[18] = 0xF0;
        b
    }

    #[test]
    fn shared_values_do_not_multiply_without_bound() {
        let head = || {
            let mut b = vec![0xDE, 0xBA, 0x00, 0x01];
            b.extend([0u8; 25]);
            b
        };
        // 40 lists, each referring twice to the previous one: 2^40 values from 800 bytes.
        let mut b = head();
        let mut prev = list(&mut b, &[]);
        for _ in 0..40 {
            prev = list(&mut b, &[(prev, 0xF0), (prev, 0xF0)]);
        }
        assert_eq!(decode(&with_root(b, prev)), None);
        // On a small scale multiple references are allowed.
        let mut b = head();
        let mut prev = list(&mut b, &[]);
        for _ in 0..3 {
            prev = list(&mut b, &[(prev, 0xF0), (prev, 0xF0)]);
        }
        assert!(matches!(decode(&with_root(b, prev)), Some(Value::List(l)) if l.len() == 2));
    }

    #[test]
    fn dates_outside_the_calendar_stay_numbers() {
        for (secs, date) in [(1e300, false), (-1e300, false), (0.0, true)] {
            let b = encode_dict(&[("d", Enc::Date(secs))]);
            let Some(Value::Map(m)) = decode(&b) else {
                panic!("decode");
            };
            assert_eq!(matches!(m["d"], Value::Date(_)), date, "{secs}");
            if !date {
                assert_eq!(m["d"], Value::Float(secs));
            }
        }
    }
}
