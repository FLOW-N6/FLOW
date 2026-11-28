//! mdplist extractor: every MDPlist (`DE BA 00 01`, see [`crate::mdplist`]) in the file becomes one
//! row – whether the file itself is one or contains them embedded (Spotlight journals: records
//! with one MDPlist each). A hit counts if the length field (offset 6) lies within the file, header
//! and root lie within it and the structure is decodable; the search then continues after it.
//! Columns: `value` (the decoded tree), `offset`, `length`. If the root is the usual list
//! `[class, number, attributes]`, `class` and `attributes` are also present directly.
//! Magic hits that are not decodable are counted and reported as a file error
//! after all readable rows have been delivered. Location: `<offset>:<length>`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, MAX_IN_MEMORY, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct MdplistExtractor;

const MAGIC: [u8; 4] = [0xDE, 0xBA, 0x00, 0x01];

/// All decodable MDPlists: (offset, length, tree) and the number of unreadable hits.
pub fn scan(b: &[u8]) -> (Vec<(usize, usize, Value)>, usize) {
    let mut out = Vec::new();
    let mut bad = 0;
    let mut p = 0;
    while let Some(i) = b[p..].windows(4).position(|w| w == MAGIC) {
        // The search reads nothing further (everything in memory): check the job's budget here,
        // otherwise a file full of false hits would stall the run. The extractor reports it.
        if flown6_guard::check().is_err() {
            break;
        }
        let at = p + i;
        let len = b
            .get(at + 6..at + 10)
            .map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as usize);
        let hit = (29..=b.len() - at)
            .contains(&len)
            .then(|| crate::mdplist::decode(&b[at..at + len]))
            .flatten();
        match hit {
            Some(v) => {
                out.push((at, len, v));
                p = at + len;
            }
            None => {
                bad += 1;
                p = at + 4;
            }
        }
    }
    (out, bad)
}

impl Extractor for MdplistExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let data = read_all(file, "mdplist", ctx.entry.size.min(MAX_IN_MEMORY))?;
        let (hits, bad) = scan(&data);
        for (i, (off, len, v)) in hits.into_iter().enumerate() {
            let mut m = IndexMap::new();
            // Attribute set `[<class>, <n>, {…}]` directly or as the first element of a list
            // (journals of iOS 15+: `[["__class:CSSearchableItemAttributeSet", 1, {…}], …]`).
            let attr_set = |x: &Value| match x {
                Value::List(l)
                    if l.len() == 3
                        && matches!(l[0], Value::Text(_))
                        && matches!(l[2], Value::Map(_)) =>
                {
                    Some((l[0].clone(), l[2].clone()))
                }
                _ => None,
            };
            let found = attr_set(&v).or_else(|| match &v {
                Value::List(l) => l.first().and_then(attr_set),
                _ => None,
            });
            if let Some((class, attrs)) = found {
                let class = match class {
                    Value::Text(t) => {
                        Value::Text(t.strip_prefix("__class:").unwrap_or(&t).to_string())
                    }
                    c => c,
                };
                m.insert("class".to_string(), class);
                m.insert("attributes".to_string(), attrs);
            }
            m.insert("offset".to_string(), Value::Int(off as i64));
            m.insert("length".to_string(), Value::Int(len as i64));
            m.insert("value".to_string(), v);
            emit(Row {
                source_ref: format!("{off}:{len}"),
                node: Value::Map(m),
                key: None,
                index: Some(i),
            })?;
        }
        flown6_guard::check().map_err(|e| ExtractError::format("mdplist", e.message()))?;
        // More than the memory limit: only the beginning was read – report instead of silently truncating.
        if ctx.entry.size > MAX_IN_MEMORY {
            return Err(ExtractError::TooLarge {
                kind: "mdplist",
                size: ctx.entry.size,
                limit: MAX_IN_MEMORY,
            });
        }
        if bad > 0 {
            return Err(ExtractError::format(
                "mdplist",
                format!("{bad} MDPlist hits not decodable"),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mdplist::{Enc, encode_dict};

    #[test]
    fn finds_embedded_records() {
        let a = encode_dict(&[("kMDItemTitle", Enc::Text("eins"))]);
        let b = encode_dict(&[("kMDItemTitle", Enc::Text("zwei"))]);
        let mut file = b"\xed\xfe\x7e\xf0junk".to_vec();
        file.extend(&a);
        file.extend(b"\x00\x01\x02");
        file.extend(&b);
        file.extend(b"\xde\xba\x00\x01\xff\xff\xff\xff"); // broken hit
        let (hits, bad) = scan(&file);
        assert_eq!(hits.len(), 2);
        assert_eq!(bad, 1);
        assert_eq!(hits[0].0, 8);
        let Value::Map(m) = &hits[1].2 else { panic!() };
        assert_eq!(m["kMDItemTitle"], Value::Text("zwei".into()));
    }
}
