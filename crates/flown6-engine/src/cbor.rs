//! CBOR (RFC 8949) into the value tree: decoding step `cbor`. Mapping: integers → `Int` (beyond
//! `i64` as text), bytes → `Bytes`, text → `Text`, array → `List`, map → `Map` (keys as
//! text: numbers in decimal, bytes as `0x…`), tags → the tagged value (tag 1, epoch time, stays the
//! number), `false`/`true`/`null`/`undefined` → `Bool`/`Null`, floating point (16/32/64 bit) → `Float`.
//! Indefinite lengths are read. Depth and size are limited; `None` on errors.

use crate::value::Value;
use indexmap::IndexMap;

const MAX_DEPTH: usize = 64;

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let x = *self.b.get(self.pos)?;
        self.pos += 1;
        Some(x)
    }

    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let end = self.pos.checked_add(n)?;
        let s = self.b.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }

    /// Argument after the initial byte; `None` for indefinite length (31).
    fn arg(&mut self, info: u8) -> Option<Option<u64>> {
        Some(Some(match info {
            0..=23 => u64::from(info),
            24 => u64::from(self.byte()?),
            25 => u64::from(u16::from_be_bytes(self.take(2)?.try_into().ok()?)),
            26 => u64::from(u32::from_be_bytes(self.take(4)?.try_into().ok()?)),
            27 => u64::from_be_bytes(self.take(8)?.try_into().ok()?),
            31 => return Some(None),
            _ => return None,
        }))
    }

    fn is_break(&self) -> bool {
        self.b.get(self.pos) == Some(&0xff)
    }

    /// Bytes or text, also in chunks (indefinite length).
    fn chunks(&mut self, major: u8, len: Option<u64>) -> Option<Vec<u8>> {
        match len {
            Some(n) => Some(self.take(usize::try_from(n).ok()?)?.to_vec()),
            None => {
                let mut out = Vec::new();
                loop {
                    if self.is_break() {
                        self.pos += 1;
                        return Some(out);
                    }
                    let ib = self.byte()?;
                    if ib >> 5 != major {
                        return None;
                    }
                    let n = self.arg(ib & 0x1f)??;
                    out.extend_from_slice(self.take(usize::try_from(n).ok()?)?);
                }
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        let ib = self.byte()?;
        let (major, info) = (ib >> 5, ib & 0x1f);
        if major == 7 {
            return Some(match info {
                20 => Value::Bool(false),
                21 => Value::Bool(true),
                22 | 23 => Value::Null,
                25 => Value::Float(f16(u16::from_be_bytes(self.take(2)?.try_into().ok()?))),
                26 => Value::Float(f64::from(f32::from_be_bytes(
                    self.take(4)?.try_into().ok()?,
                ))),
                27 => Value::Float(f64::from_be_bytes(self.take(8)?.try_into().ok()?)),
                0..=19 => Value::Int(i64::from(info)),
                24 => Value::Int(i64::from(self.byte()?)),
                _ => return None,
            });
        }
        let len = self.arg(info)?;
        Some(match major {
            0 => {
                let n = len?;
                i64::try_from(n).map_or_else(|_| Value::Text(n.to_string()), Value::Int)
            }
            1 => {
                let n = len?;
                i64::try_from(n).map_or_else(
                    |_| Value::Text(format!("-{}", u128::from(n) + 1)),
                    |x| Value::Int(-1 - x),
                )
            }
            2 => Value::Bytes(self.chunks(2, len)?),
            3 => Value::Text(String::from_utf8(self.chunks(3, len)?).ok()?),
            4 => {
                let mut l = Vec::new();
                match len {
                    Some(n) => {
                        for _ in 0..n {
                            l.push(self.value(depth + 1)?);
                        }
                    }
                    None => {
                        while !self.is_break() {
                            l.push(self.value(depth + 1)?);
                        }
                        self.pos += 1;
                    }
                }
                Value::List(l)
            }
            5 => {
                let mut m = IndexMap::new();
                let mut pair = |r: &mut Self| -> Option<()> {
                    let k = key_text(r.value(depth + 1)?);
                    let v = r.value(depth + 1)?;
                    m.insert(k, v);
                    Some(())
                };
                match len {
                    Some(n) => {
                        for _ in 0..n {
                            pair(self)?;
                        }
                    }
                    None => {
                        while !self.is_break() {
                            pair(self)?;
                        }
                        self.pos += 1;
                    }
                }
                Value::Map(m)
            }
            6 => self.value(depth + 1)?,
            _ => return None,
        })
    }
}

fn key_text(k: Value) -> String {
    match k {
        Value::Text(s) => s,
        Value::Int(i) => i.to_string(),
        Value::Bytes(b) => format!("0x{}", flown6_catalog::hex(&b)),
        other => other.to_json().to_string(),
    }
}

/// IEEE 754 half precision.
fn f16(h: u16) -> f64 {
    let exp = (h >> 10) & 0x1f;
    let mant = f64::from(h & 0x3ff);
    let v = match exp {
        0 => mant * 2f64.powi(-24),
        31 if mant == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + mant / 1024.0) * 2f64.powi(i32::from(e) - 15),
    };
    if h & 0x8000 != 0 { -v } else { v }
}

/// Decodes exactly one CBOR value that occupies all the bytes.
pub fn decode(b: &[u8]) -> Option<Value> {
    let mut r = Reader { b, pos: 0 };
    let v = r.value(0)?;
    (r.pos == b.len()).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8949_examples() {
        let h = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
                .collect()
        };
        assert_eq!(decode(&h("1903e8")), Some(Value::Int(1000)));
        assert_eq!(decode(&h("3903e7")), Some(Value::Int(-1000)));
        assert_eq!(decode(&h("f93e00")), Some(Value::Float(1.5)));
        assert_eq!(decode(&h("6449455446")), Some(Value::Text("IETF".into())));
        assert_eq!(decode(&h("f6")), Some(Value::Null));
        // {"a": 1, "b": [2, 3]}
        let Some(Value::Map(m)) = decode(&h("a26161016162820203")) else {
            panic!("map");
        };
        assert_eq!(m["a"], Value::Int(1));
        assert_eq!(m["b"], Value::List(vec![Value::Int(2), Value::Int(3)]));
        // indefinite lengths: (_ "strea", "ming"), [_ 1, [2, 3]]
        assert_eq!(
            decode(&h("7f657374726561646d696e67ff")),
            Some(Value::Text("streaming".into()))
        );
        assert!(matches!(decode(&h("9f018202039f0405ffff")), Some(Value::List(l)) if l.len() == 3));
        // Tag 1 (epoch time) → number
        assert_eq!(decode(&h("c11a514b67b0")), Some(Value::Int(1_363_896_240)));
        // trailing data after the value or truncated → None
        assert_eq!(decode(&h("0101")), None);
        assert_eq!(decode(&h("1903")), None);
    }
}
