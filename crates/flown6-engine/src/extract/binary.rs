//! binary extractor (stage 2): an interpreter for a subset of Kaitai Struct.
//!
//! Instead of generating Rust code from `.ksy` (that would need an engine release per format, against
//! guiding principle 2), the engine interprets `.ksy` files at run time. Supported
//! (documented in `docs/kaitai-subset.md`):
//!
//! - `meta`: `endian` (`le`/`be`), `encoding`
//! - `seq` with `id`, `type`, `size`, `size-eos`, `encoding`, `terminator`, `pad-right`,
//!   `contents`, `enum`, `repeat: eos|expr`, `repeat-expr`
//! - types `u1 u2 u4 u8 s1 s2 s4 s8 f4 f8` (with `le`/`be` suffix), `str`, `strz`, bytes (without `type`),
//!   user-defined types from `types` (with `size` as a substream)
//! - size and repeat expressions: integer, name of an earlier field of the same structure,
//!   or `<name> <+|-|*> <integer>`
//! - `enums`
//!
//! Everything else (`instances`, `process`, `if`, expressions) is rejected on load, not ignored.

use super::{Emit, ExtractCtx, ExtractError, Extractor, emit_selected, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use serde_yaml::Value as Y;
use std::path::Path;

pub struct BinaryExtractor;

const MAX_DEPTH: usize = 32;
const MAX_ITEMS: usize = 10_000_000;
/// Base budget of fields read (plus one per data byte): nested `repeat-expr` over
/// elements that consume no bytes would otherwise grow multiplicatively (time and memory).
const MAX_FIELDS: usize = 1 << 20;

impl Extractor for BinaryExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let ksy_rel = spec
            .ksy
            .as_deref()
            .ok_or_else(|| ExtractError::format("binary", "ksy missing"))?;
        let ksy = Ksy::load(ctx.catalog_root, ksy_rel)?;
        let data = read_all(file, "binary", ctx.entry.size)?;
        let root = ksy.parse(&data)?;
        emit_selected(&root, spec.records.as_deref().unwrap_or("$"), emit)
    }
}

fn ferr(d: impl Into<String>) -> ExtractError {
    ExtractError::format("ksy", d)
}

#[derive(Debug, Clone)]
pub struct Ksy {
    endian_be: bool,
    encoding: String,
    root: Vec<Attr>,
    types: IndexMap<String, Vec<Attr>>,
    enums: IndexMap<String, IndexMap<i64, String>>,
}

#[derive(Debug, Clone)]
struct Attr {
    id: String,
    ty: Option<String>,
    size: Option<Expr>,
    size_eos: bool,
    encoding: Option<String>,
    terminator: Option<u8>,
    pad_right: Option<u8>,
    contents: Option<Vec<u8>>,
    en: Option<String>,
    repeat: Repeat,
}

#[derive(Debug, Clone)]
enum Repeat {
    None,
    Eos,
    Expr(Expr),
}

#[derive(Debug, Clone)]
enum Expr {
    Lit(i64),
    Ref(String, Option<(char, i64)>),
}

impl Expr {
    fn parse(y: &Y) -> Result<Expr, ExtractError> {
        match y {
            Y::Number(n) => n
                .as_i64()
                .map(Expr::Lit)
                .ok_or_else(|| ferr("number expected")),
            Y::String(s) => {
                let parts: Vec<&str> = s.split_whitespace().collect();
                let ident = |x: &str| {
                    !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                };
                match parts.as_slice() {
                    [n] if n.parse::<i64>().is_ok() => Ok(Expr::Lit(n.parse().unwrap_or(0))),
                    [name] if ident(name) => Ok(Expr::Ref((*name).to_string(), None)),
                    [name, op, k] if ident(name) && ["+", "-", "*"].contains(op) => {
                        let k: i64 = k
                            .parse()
                            .map_err(|_| ferr(format!("expression not supported: {s}")))?;
                        Ok(Expr::Ref(
                            (*name).to_string(),
                            op.chars().next().map(|c| (c, k)),
                        ))
                    }
                    _ => Err(ferr(format!("expression not supported: {s}"))),
                }
            }
            _ => Err(ferr("expression not supported")),
        }
    }

    fn eval(&self, scope: &IndexMap<String, Value>) -> Result<i64, ExtractError> {
        match self {
            Expr::Lit(n) => Ok(*n),
            Expr::Ref(name, op) => {
                let v = match scope.get(name) {
                    Some(Value::Int(i)) => *i,
                    _ => return Err(ferr(format!("field `{name}` is not a number (yet)"))),
                };
                Ok(match op {
                    None => v,
                    Some(('+', k)) => v.saturating_add(*k),
                    Some(('-', k)) => v.saturating_sub(*k),
                    Some(('*', k)) => v.saturating_mul(*k),
                    Some(_) => v,
                })
            }
        }
    }
}

fn get<'a>(m: &'a serde_yaml::Mapping, k: &str) -> Option<&'a Y> {
    m.get(Y::String(k.to_string()))
}

fn as_str(y: &Y) -> Option<String> {
    match y {
        Y::String(s) => Some(s.clone()),
        Y::Number(n) => Some(n.to_string()),
        Y::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

const ALLOWED_ATTR_KEYS: &[&str] = &[
    "id",
    "type",
    "size",
    "size-eos",
    "encoding",
    "terminator",
    "pad-right",
    "contents",
    "enum",
    "repeat",
    "repeat-expr",
    "doc",
    "doc-ref",
    "-orig-id",
];

impl Ksy {
    pub fn load(catalog_root: &Path, rel: &str) -> Result<Ksy, ExtractError> {
        let p = Path::new(rel);
        // Only plain names below the catalog: no `..`, no root and no drive prefix (`C:x` is
        // not absolute on Windows, but replaces the catalog root when joined).
        if p.is_absolute()
            || rel.contains(':')
            || !p.components().all(|c| {
                matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            })
        {
            return Err(ferr("ksy path must be relative to the catalog"));
        }
        // Also from a packed catalog (`catalog.zip`, ADR 0093).
        let text = flown6_catalog::pack::read_to_string(&catalog_root.join(p))
            .map_err(|e| ferr(format!("{rel}: {e}")))?;
        Ksy::parse_text(&text)
    }

    pub fn parse_text(text: &str) -> Result<Ksy, ExtractError> {
        let y: Y = serde_yaml::from_str(text).map_err(|e| ferr(e.to_string()))?;
        let Y::Mapping(top) = y else {
            return Err(ferr("ksy is not a mapping"));
        };
        for k in top.keys() {
            let k = as_str(k).unwrap_or_default();
            if !["meta", "seq", "types", "enums", "doc", "doc-ref"].contains(&k.as_str()) {
                return Err(ferr(format!(
                    "`{k}` is not part of the supported Kaitai subset"
                )));
            }
        }
        let meta = get(&top, "meta").and_then(Y::as_mapping);
        let endian_be = meta
            .and_then(|m| get(m, "endian"))
            .and_then(as_str)
            .as_deref()
            == Some("be");
        let encoding = meta
            .and_then(|m| get(m, "encoding"))
            .and_then(as_str)
            .unwrap_or_else(|| "UTF-8".into());
        let root = parse_seq(get(&top, "seq"))?;
        let mut types = IndexMap::new();
        if let Some(Y::Mapping(t)) = get(&top, "types") {
            for (k, v) in t {
                let name = as_str(k).ok_or_else(|| ferr("type name"))?;
                let Y::Mapping(tm) = v else {
                    return Err(ferr(format!("type {name} is not a mapping")));
                };
                for key in tm.keys() {
                    let key = as_str(key).unwrap_or_default();
                    if !["seq", "doc", "doc-ref"].contains(&key.as_str()) {
                        return Err(ferr(format!("type {name}: `{key}` not supported")));
                    }
                }
                types.insert(name, parse_seq(get(tm, "seq"))?);
            }
        }
        let mut enums = IndexMap::new();
        if let Some(Y::Mapping(e)) = get(&top, "enums") {
            for (k, v) in e {
                let name = as_str(k).ok_or_else(|| ferr("enum name"))?;
                let mut map = IndexMap::new();
                if let Y::Mapping(vals) = v {
                    for (n, label) in vals {
                        let n = match n {
                            Y::Number(x) => x.as_i64(),
                            Y::String(s) => parse_int(s),
                            _ => None,
                        }
                        .ok_or_else(|| ferr(format!("enum {name}: key is not a number")))?;
                        let label = match label {
                            Y::Mapping(lm) => get(lm, "id").and_then(as_str),
                            other => as_str(other),
                        }
                        .unwrap_or_default();
                        map.insert(n, label);
                    }
                }
                enums.insert(name, map);
            }
        }
        Ok(Ksy {
            endian_be,
            encoding,
            root,
            types,
            enums,
        })
    }

    pub fn parse(&self, data: &[u8]) -> Result<Value, ExtractError> {
        let mut pos = 0usize;
        let mut budget = MAX_FIELDS.saturating_add(data.len());
        Ok(Value::Map(self.parse_struct(
            &self.root,
            data,
            &mut pos,
            0,
            &mut budget,
        )?))
    }

    fn parse_struct(
        &self,
        attrs: &[Attr],
        data: &[u8],
        pos: &mut usize,
        depth: usize,
        budget: &mut usize,
    ) -> Result<IndexMap<String, Value>, ExtractError> {
        if depth > MAX_DEPTH {
            return Err(ferr("nesting too deep"));
        }
        let mut scope = IndexMap::new();
        for a in attrs {
            let v = match &a.repeat {
                Repeat::None => self.parse_attr(a, data, pos, &scope, depth, budget)?,
                Repeat::Eos => {
                    let mut items = Vec::new();
                    while *pos < data.len() {
                        let before = *pos;
                        items.push(self.parse_attr(a, data, pos, &scope, depth, budget)?);
                        if *pos == before || items.len() > MAX_ITEMS {
                            return Err(ferr(format!("{}: repetition without progress", a.id)));
                        }
                    }
                    Value::List(items)
                }
                Repeat::Expr(e) => {
                    let n = usize::try_from(e.eval(&scope)?)
                        .map_err(|_| ferr(format!("{}: negative count", a.id)))?;
                    if n > MAX_ITEMS || n > data.len().saturating_sub(*pos).saturating_add(1) * 8 {
                        return Err(ferr(format!("{}: count {n} implausible", a.id)));
                    }
                    let mut items = Vec::with_capacity(n.min(4096));
                    for _ in 0..n {
                        items.push(self.parse_attr(a, data, pos, &scope, depth, budget)?);
                    }
                    Value::List(items)
                }
            };
            scope.insert(a.id.clone(), v);
        }
        Ok(scope)
    }

    fn take<'d>(
        data: &'d [u8],
        pos: &mut usize,
        n: usize,
        id: &str,
    ) -> Result<&'d [u8], ExtractError> {
        let end = pos
            .checked_add(n)
            .filter(|e| *e <= data.len())
            .ok_or_else(|| ferr(format!("{id}: data ends prematurely")))?;
        let s = &data[*pos..end];
        *pos = end;
        Ok(s)
    }

    fn parse_attr(
        &self,
        a: &Attr,
        data: &[u8],
        pos: &mut usize,
        scope: &IndexMap<String, Value>,
        depth: usize,
        budget: &mut usize,
    ) -> Result<Value, ExtractError> {
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| ferr(format!("{}: too many fields", a.id)))?;
        if let Some(c) = &a.contents {
            let got = Self::take(data, pos, c.len(), &a.id)?;
            if got != c.as_slice() {
                return Err(ferr(format!("{}: expected signature does not match", a.id)));
            }
            return Ok(Value::Bytes(got.to_vec()));
        }
        let size = match (&a.size, a.size_eos) {
            (Some(e), _) => Some(
                usize::try_from(e.eval(scope)?)
                    .map_err(|_| ferr(format!("{}: negative size", a.id)))?,
            ),
            (None, true) => Some(data.len().saturating_sub(*pos)),
            (None, false) => None,
        };
        let ty = a.ty.as_deref();
        let v = match ty {
            None => Value::Bytes(
                Self::take(
                    data,
                    pos,
                    size.ok_or_else(|| ferr(format!("{}: bytes without size", a.id)))?,
                    &a.id,
                )?
                .to_vec(),
            ),
            Some("str") | Some("strz") => {
                let raw = match size {
                    Some(n) => {
                        let mut s = Self::take(data, pos, n, &a.id)?;
                        if let Some(p) = a.pad_right {
                            while s.last() == Some(&p) {
                                s = &s[..s.len() - 1];
                            }
                        }
                        let term = a
                            .terminator
                            .or(if ty == Some("strz") { Some(0) } else { None });
                        if let Some(t) = term
                            && let Some(i) = s.iter().position(|b| *b == t)
                        {
                            s = &s[..i];
                        }
                        s
                    }
                    None => {
                        let t = a.terminator.unwrap_or(0);
                        let rest = &data[(*pos).min(data.len())..];
                        let i = rest
                            .iter()
                            .position(|b| *b == t)
                            .ok_or_else(|| ferr(format!("{}: terminator missing", a.id)))?;
                        let s = &rest[..i];
                        *pos += i + 1;
                        s
                    }
                };
                Value::Text(decode(raw, a.encoding.as_deref().unwrap_or(&self.encoding)))
            }
            Some(t) if is_prim(t) => self.prim(t, data, pos, &a.id)?,
            Some(t) => {
                let attrs = self
                    .types
                    .get(t)
                    .ok_or_else(|| ferr(format!("{}: type `{t}` unknown", a.id)))?;
                match size {
                    Some(n) => {
                        let sub = Self::take(data, pos, n, &a.id)?;
                        let mut p = 0usize;
                        Value::Map(self.parse_struct(attrs, sub, &mut p, depth + 1, budget)?)
                    }
                    None => Value::Map(self.parse_struct(attrs, data, pos, depth + 1, budget)?),
                }
            }
        };
        if let (Some(en), Value::Int(i)) = (&a.en, &v) {
            let m = self
                .enums
                .get(en)
                .ok_or_else(|| ferr(format!("enum `{en}` unknown")))?;
            return Ok(m.get(i).map_or(v.clone(), |s| Value::Text(s.clone())));
        }
        Ok(v)
    }

    fn prim(&self, t: &str, data: &[u8], pos: &mut usize, id: &str) -> Result<Value, ExtractError> {
        let (base, be) = match t.strip_suffix("le") {
            Some(b) => (b, false),
            None => match t.strip_suffix("be") {
                Some(b) => (b, true),
                None => (t, self.endian_be),
            },
        };
        let n: usize = base[1..]
            .parse()
            .map_err(|_| ferr(format!("{id}: type {t}")))?;
        let b = Self::take(data, pos, n, id)?;
        let mut buf = [0u8; 8];
        if be {
            buf[8 - n..].copy_from_slice(b);
            buf.reverse();
        } else {
            buf[..n].copy_from_slice(b);
        }
        let u = u64::from_le_bytes(buf);
        Ok(match base.as_bytes()[0] {
            b'u' => i64::try_from(u).map_or_else(|_| Value::Text(u.to_string()), Value::Int),
            b's' => {
                let shift = 64 - 8 * n as u32;
                Value::Int(((u << shift) as i64) >> shift)
            }
            _ => {
                if n == 4 {
                    Value::Float(f64::from(f32::from_bits(u as u32)))
                } else {
                    Value::Float(f64::from_bits(u))
                }
            }
        })
    }
}

fn is_prim(t: &str) -> bool {
    let base = t
        .strip_suffix("le")
        .or_else(|| t.strip_suffix("be"))
        .unwrap_or(t);
    matches!(
        base,
        "u1" | "u2" | "u4" | "u8" | "s1" | "s2" | "s4" | "s8" | "f4" | "f8"
    )
}

fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x") {
        i64::from_str_radix(h, 16).ok()
    } else {
        s.parse().ok()
    }
}

fn decode(raw: &[u8], enc: &str) -> String {
    // UTF-16 ends at the first U+0000: `terminator` and `pad-right` work byte by byte and cannot
    // express a 2-byte end (fixed-length fields, lengths including the terminator).
    let utf16 = |conv: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| conv(*c))
            .take_while(|&u| u != 0)
            .collect();
        String::from_utf16_lossy(&units)
    };
    match enc.to_ascii_uppercase().replace('_', "-").as_str() {
        "UTF-16LE" => utf16(u16::from_le_bytes),
        "UTF-16BE" => utf16(u16::from_be_bytes),
        "ISO-8859-1" | "LATIN1" => raw.iter().map(|b| *b as char).collect(),
        _ => String::from_utf8_lossy(raw).into_owned(),
    }
}

fn parse_seq(y: Option<&Y>) -> Result<Vec<Attr>, ExtractError> {
    let Some(y) = y else { return Ok(Vec::new()) };
    let Y::Sequence(items) = y else {
        return Err(ferr("seq is not a list"));
    };
    let mut out = Vec::new();
    for it in items {
        let Y::Mapping(m) = it else {
            return Err(ferr("seq entry is not a mapping"));
        };
        for k in m.keys() {
            let k = as_str(k).unwrap_or_default();
            if !ALLOWED_ATTR_KEYS.contains(&k.as_str()) {
                return Err(ferr(format!(
                    "attribute key `{k}` is not part of the supported Kaitai subset"
                )));
            }
        }
        let id = get(m, "id")
            .and_then(as_str)
            .ok_or_else(|| ferr("seq entry without id"))?;
        let repeat = match get(m, "repeat").and_then(as_str).as_deref() {
            None => Repeat::None,
            Some("eos") => Repeat::Eos,
            Some("expr") => Repeat::Expr(Expr::parse(
                get(m, "repeat-expr").ok_or_else(|| ferr(format!("{id}: repeat-expr missing")))?,
            )?),
            Some(o) => return Err(ferr(format!("{id}: repeat: {o} not supported"))),
        };
        let contents = match get(m, "contents") {
            None => None,
            Some(Y::String(s)) => Some(s.as_bytes().to_vec()),
            Some(Y::Sequence(l)) => {
                let mut b = Vec::new();
                for x in l {
                    match x {
                        Y::Number(n) => b.push(
                            u8::try_from(n.as_u64().unwrap_or(256))
                                .map_err(|_| ferr(format!("{id}: contents")))?,
                        ),
                        Y::String(s) => b.extend_from_slice(s.as_bytes()),
                        _ => return Err(ferr(format!("{id}: contents"))),
                    }
                }
                Some(b)
            }
            Some(_) => return Err(ferr(format!("{id}: contents"))),
        };
        let byte = |k: &str| -> Result<Option<u8>, ExtractError> {
            match get(m, k) {
                None => Ok(None),
                Some(Y::Number(n)) => n
                    .as_u64()
                    .and_then(|x| u8::try_from(x).ok())
                    .map(Some)
                    .ok_or_else(|| ferr(format!("{id}: {k}"))),
                Some(_) => Err(ferr(format!("{id}: {k}"))),
            }
        };
        out.push(Attr {
            ty: get(m, "type").and_then(as_str),
            size: get(m, "size").map(Expr::parse).transpose()?,
            size_eos: matches!(get(m, "size-eos"), Some(Y::Bool(true))),
            encoding: get(m, "encoding").and_then(as_str),
            terminator: byte("terminator")?,
            pad_right: byte("pad-right")?,
            contents,
            en: get(m, "enum").and_then(as_str),
            repeat,
            id,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ksy_path_stays_in_the_catalog() {
        let d = tempfile::tempdir().expect("tmp");
        // On Windows, joining a drive-relative path escapes the temporary directory.
        #[cfg(not(windows))]
        std::fs::write(d.path().join("C:x.ksy"), "meta: {}").expect("w");
        for bad in [
            "/etc/passwd",
            "../x.ksy",
            "a/../../x.ksy",
            "C:x.ksy",
            "C:/x.ksy",
        ] {
            let err = Ksy::load(d.path(), bad).expect_err(bad).to_string();
            assert!(err.contains("relative to the catalog"), "{bad}: {err}");
        }
    }

    const KSY: &str = r#"
meta: { id: demo, endian: le, encoding: UTF-8, license: CC0-1.0 }
seq:
  - { id: magic, contents: [0x57, 0x42] }
  - { id: count, type: u2 }
  - { id: records, type: rec, repeat: expr, repeat-expr: count }
types:
  rec:
    seq:
      - { id: kind, type: u1, enum: kinds }
      - { id: ts, type: s4 }
      - { id: name, type: str, size: 8, terminator: 0 }
      - { id: blen, type: u1 }
      - { id: blob, size: blen }
enums:
  kinds: { 1: login, 2: logout }
"#;

    fn sample() -> Vec<u8> {
        let mut d = b"WB".to_vec();
        d.extend_from_slice(&2u16.to_le_bytes());
        for (k, ts, name) in [(1u8, 100i32, "alpha"), (2, -5, "omega123")] {
            d.push(k);
            d.extend_from_slice(&ts.to_le_bytes());
            let mut n = name.as_bytes().to_vec();
            n.resize(8, 0);
            d.extend_from_slice(&n);
            d.push(2);
            d.extend_from_slice(&[0xAA, 0xBB]);
        }
        d
    }

    #[test]
    fn parses_subset() {
        let k = Ksy::parse_text(KSY).expect("ksy");
        let v = k.parse(&sample()).expect("parse");
        let rows = crate::value::select(&v, &crate::value::parse_path("$.records[*]").expect("p"));
        assert_eq!(rows.len(), 2);
        assert_eq!(
            crate::value::lookup(rows[0].value, None, None, "kind"),
            Some(Value::Text("login".into()))
        );
        assert_eq!(
            crate::value::lookup(rows[1].value, None, None, "ts"),
            Some(Value::Int(-5))
        );
        assert_eq!(
            crate::value::lookup(rows[0].value, None, None, "name"),
            Some(Value::Text("alpha".into()))
        );
        assert_eq!(
            crate::value::lookup(rows[1].value, None, None, "blob"),
            Some(Value::Bytes(vec![0xAA, 0xBB]))
        );
    }

    #[test]
    fn rejects_unsupported_and_truncated() {
        assert!(Ksy::parse_text(&format!("{KSY}\ninstances: {{}}\n")).is_err());
        assert!(
            Ksy::parse_text(&KSY.replace("repeat-expr: count", "repeat-expr: count * 2 + 1"))
                .is_err()
        );
        let k = Ksy::parse_text(KSY).expect("ksy");
        let d = sample();
        for n in 0..d.len() {
            let _ = k.parse(&d[..n]);
        }
        assert!(k.parse(b"XX\x01\x00").is_err());
    }

    /// Corrupted data (bit flips with a fixed seed, length fields set to u16::MAX) and malicious
    /// `.ksy`: nested repetitions without consumption, self-recursion. No panic, fast.
    #[test]
    fn hostile_data_and_ksy_terminate() {
        let k = Ksy::parse_text(KSY).expect("ksy");
        let d = sample();
        let mut x = 0x1234_5678_9ABC_DEF0u64;
        for _ in 0..2000 {
            let mut m = d.clone();
            for _ in 0..3 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let i = (x as usize) % m.len();
                m[i] ^= 1 << ((x >> 40) % 8);
            }
            let _ = k.parse(&m);
        }
        let mut big = d.clone();
        big[2] = 0xFF;
        big[3] = 0xFF;
        assert!(k.parse(&big).is_err());

        let t = std::time::Instant::now();
        let bomb = "seq:\n  - { id: a, type: l1, repeat: expr, repeat-expr: 1000 }\n\
            types:\n  l1: { seq: [ { id: b, type: l2, repeat: expr, repeat-expr: 1000 } ] }\n  \
            l2: { seq: [ { id: c, type: l3, repeat: expr, repeat-expr: 1000 } ] }\n  \
            l3: { seq: [ { id: z, size: 0 } ] }\n";
        let k = Ksy::parse_text(bomb).expect("bomb");
        assert!(k.parse(&[0u8; 200]).is_err());
        let rec = "seq:\n  - { id: a, type: t }\ntypes:\n  t: { seq: [ { id: x, type: t, repeat: expr, repeat-expr: 2 } ] }\n";
        let k = Ksy::parse_text(rec).expect("rec");
        assert!(k.parse(&[0u8; 16]).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(10));
    }
}
