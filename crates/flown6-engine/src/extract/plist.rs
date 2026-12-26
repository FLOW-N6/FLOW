//! plist extractor: binary and XML; NSKeyedArchiver is resolved before path selection.

use super::shared::Parsed;
use super::{Emit, ExtractCtx, ExtractError, Extractor, emit_selected, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct PlistExtractor;

impl Extractor for PlistExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let path = spec.path.as_deref().unwrap_or("$");
        let parse_plist = |data: &[u8]| -> Result<Value, ExtractError> {
            let (root, skipped) = parse_counted(data)?;
            if skipped != Default::default() {
                ctx.report.borrow_mut().note(format!(
                    "keychain: {} entries could not be decrypted and are missing, {} more are listed without their secret",
                    skipped.entries, skipped.secrets
                ));
            }
            Ok(root)
        };
        // Unencrypted, the tree depends only on the file: several descriptions of the same
        // plist (keychain, Wi-Fi lists) share it ([`super::shared`]).
        if spec.cipher.is_none()
            && let Some(cache) = ctx.shared
            && let Some(root) = cache.get(&ctx.entry.path, "", |room| {
                let root = parse_plist(&read_all(file, "plist", ctx.entry.size)?)?;
                // No room: the tree serves only this job; the others read for themselves.
                Ok::<_, ExtractError>(if room.grow(tree_bytes(&root)) {
                    Parsed::Share(root)
                } else {
                    Parsed::DeclineWith(root)
                })
            })?
        {
            return emit_selected(&root, path, emit);
        }
        let data = read_all(file, "plist", ctx.entry.size)?;
        let root = match &spec.cipher {
            Some(c) if c.kind == flown6_catalog::model::CipherKind::ChachapolyRecord => {
                match crate::aes_record::chachapoly_decrypt(&data, c, ctx.keychain)
                    .map_err(|e| ExtractError::format("chachapoly_record", e))?
                {
                    Some(plain) => parse_plist(&plain)?,
                    None => parse_plist(&data)?,
                }
            }
            Some(c) => parse_plist(
                &crate::aes_record::decrypt(&data, c, ctx.keychain)
                    .map_err(|e| ExtractError::format("aes_gcm_record", e))?,
            )?,
            None => parse_plist(&data)?,
        };
        emit_selected(&root, path, emit)
    }
}

/// Estimated memory footprint of a held tree (without recursion: trees are up to
/// [`MAX_PLIST_DEPTH`] deep, resolved archives are limited by [`MAX_DEPTH`]).
fn tree_bytes(root: &Value) -> u64 {
    let mut total = 0usize;
    let mut todo = vec![root];
    while let Some(v) = todo.pop() {
        total += 32;
        match v {
            Value::Text(t) => total += t.len(),
            Value::Bytes(b) => total += b.len(),
            Value::List(l) => todo.extend(l),
            Value::Map(m) => {
                for (k, x) in m {
                    total += 40 + k.len();
                    todo.push(x);
                }
            }
            _ => {}
        }
    }
    total as u64
}

/// Deepest nesting of arrays and dictionaries of a plist. Deeper trees could
/// be read, but any recursive processing afterwards (converting, freeing) would run into a
/// stack overflow, and that terminates the process.
const MAX_PLIST_DEPTH: usize = 128;

/// Reads a plist (binary, XML or ASCII) from untrusted bytes. Like
/// `plist::Value::from_reader`, but with limits for nesting and – for binary plists,
/// whose objects may be referenced multiple times – for the number of values after resolving.
pub(crate) fn read_value(data: &[u8]) -> Result<plist::Value, String> {
    if data.starts_with(b"bplist00") {
        check_bplist(data)?;
    }
    let v = match plist::Value::from_reader(std::io::Cursor::new(data)) {
        Ok(v) => v,
        Err(e) => match unrepresentable_dates_as_reals(data, &e.to_string()) {
            Some(fixed) => {
                plist::Value::from_reader(std::io::Cursor::new(fixed)).map_err(|e| e.to_string())?
            }
            None => return Err(e.to_string()),
        },
    };
    if deeper_than(&v, MAX_PLIST_DEPTH) {
        drop_flat(v);
        return Err(format!("nesting deeper than {MAX_PLIST_DEPTH} levels"));
    }
    Ok(v)
}

/// Most dates the reader can't represent (NaN, infinite or far outside the calendar – apps
/// write `DBL_MAX` as "never") would fail the whole file. In a binary plist such a date
/// is an object `0x33` with an 8-byte float of seconds since 2001; it is turned into a real
/// (`0x23`, same 8 bytes) so the file is read and the value stays visible as a number. Each
/// error names the offset of one object; at most this many are rewritten.
const MAX_DATE_FIXES: usize = 4096;

fn unrepresentable_dates_as_reals(data: &[u8], first_error: &str) -> Option<Vec<u8>> {
    if !data.starts_with(b"bplist00") {
        return None;
    }
    let offset_of = |msg: &str| -> Option<usize> {
        if !msg.contains("OverflowOrNanDate") {
            return None;
        }
        let tail = msg.split("offset ").nth(1)?;
        tail.trim_end_matches(')').trim().parse().ok()
    };
    let mut fixed = data.to_vec();
    let mut off = offset_of(first_error)?;
    for _ in 0..MAX_DATE_FIXES {
        if fixed.get(off) != Some(&0x33) || fixed.len() < off + 9 {
            return None;
        }
        fixed[off] = 0x23;
        match plist::Value::from_reader(std::io::Cursor::new(&fixed)) {
            Ok(_) => return Some(fixed),
            Err(e) => off = offset_of(&e.to_string())?,
        }
    }
    None
}

fn deeper_than(root: &plist::Value, max: usize) -> bool {
    let mut todo = vec![(root, 0usize)];
    while let Some((v, depth)) = todo.pop() {
        if depth > max {
            return true;
        }
        match v {
            plist::Value::Array(a) => todo.extend(a.iter().map(|x| (x, depth + 1))),
            plist::Value::Dictionary(d) => todo.extend(d.values().map(|x| (x, depth + 1))),
            _ => {}
        }
    }
    false
}

/// Frees an arbitrarily deep tree, without recursion.
fn drop_flat(root: plist::Value) {
    let mut todo = vec![root];
    while let Some(v) = todo.pop() {
        match v {
            plist::Value::Array(a) => todo.extend(a),
            plist::Value::Dictionary(d) => todo.extend(d.into_iter().map(|(_, x)| x)),
            _ => {}
        }
    }
}

/// Checks a binary plist before it is read: the reader inserts a multiply referenced
/// object anew at every position. With 40 arrays, each referring twice to the next,
/// 200 bytes would yield 2^40 values. Rejected is whatever resolves to more values than
/// four times the file size in bytes (at least [`MAX_NODES`]), copies more text and data
/// than sixteen times the file size (at least 256 MiB), is nested deeper than
/// [`MAX_PLIST_DEPTH`] or refers to itself. Everything else, including any
/// broken structure, is judged by the reader itself.
fn check_bplist(d: &[u8]) -> Result<(), String> {
    let be = |b: &[u8]| b.iter().fold(0u64, |a, x| a << 8 | u64::from(*x));
    let Some(trailer) = d.len().checked_sub(32).filter(|t| *t >= 8) else {
        return Ok(());
    };
    let (off_size, ref_size) = (usize::from(d[trailer + 6]), usize::from(d[trailer + 7]));
    if !matches!(off_size, 1 | 2 | 3 | 4 | 8) || !matches!(ref_size, 1 | 2 | 3 | 4 | 8) {
        return Ok(());
    }
    let word = |at: usize| usize::try_from(be(&d[trailer + at..trailer + at + 8])).ok();
    let (Some(count), Some(root), Some(table)) = (word(8), word(16), word(24)) else {
        return Ok(());
    };
    let fits = count
        .checked_mul(off_size)
        .and_then(|n| n.checked_add(table))
        .is_some_and(|end| end <= trailer);
    if !fits || root >= count {
        return Ok(());
    }
    // An object: (number of references, location of the references) for array and dictionary, otherwise the
    // bytes of its content. `None`: not readable; the reader reports that.
    enum Obj {
        Container(usize, usize),
        Leaf(u64),
    }
    let object = |index: usize| -> Option<Obj> {
        let at = table + index * off_size;
        let mut p = usize::try_from(be(&d[at..at + off_size])).ok()?;
        let token = *d.get(p)?;
        p += 1;
        let len = if token & 0x0f == 0x0f {
            let bytes = 1usize << (*d.get(p)? & 0x03);
            let v = be(d.get(p + 1..p + 1 + bytes)?);
            p += 1 + bytes;
            usize::try_from(v).ok()?
        } else {
            usize::from(token & 0x0f)
        };
        let refs = match token >> 4 {
            0xa => len,
            0xd => len.checked_mul(2)?,
            0x4 | 0x5 => return Some(Obj::Leaf(len as u64)),
            0x6 => return Some(Obj::Leaf((len as u64).saturating_mul(2))),
            _ => return Some(Obj::Leaf(0)),
        };
        let end = refs.checked_mul(ref_size)?.checked_add(p)?;
        (end <= trailer).then_some(Obj::Container(refs, p))
    };
    let max_values = d.len().saturating_mul(4).max(MAX_NODES) as u64;
    let max_bytes = (d.len() as u64).saturating_mul(16).max(256 << 20);
    let too_large = |values: u64, bytes: u64| {
        (values > max_values || bytes > max_bytes).then(|| {
            format!(
                "binary plist resolves to more than {max_values} values or {max_bytes} bytes (multiply referenced objects)"
            )
        })
    };
    // Per object after resolving: number of values (0 = not yet determined) and bytes of content.
    let mut values = vec![0u64; count];
    let mut bytes = vec![0u64; count];
    let mut open = vec![false; count];
    // (object, next reference, number of references, location of references, values, bytes of the children)
    let mut stack: Vec<(usize, usize, usize, usize, u64, u64)> = Vec::new();
    match object(root) {
        Some(Obj::Container(n, at)) => {
            open[root] = true;
            stack.push((root, 0, n, at, 0, 0));
        }
        _ => return Ok(()),
    }
    while let Some(top) = stack.last_mut() {
        let (index, next, n, at) = (top.0, top.1, top.2, top.3);
        let (v, b) = if next == n {
            let done = (top.4.saturating_add(1), top.5);
            stack.pop();
            (values[index], bytes[index], open[index]) = (done.0, done.1, false);
            done
        } else {
            top.1 += 1;
            let r = at + next * ref_size;
            let Some(child) = usize::try_from(be(&d[r..r + ref_size]))
                .ok()
                .filter(|c| *c < count)
            else {
                continue;
            };
            if open[child] {
                return Err("binary plist refers to itself".into());
            }
            if values[child] == 0 {
                match object(child) {
                    Some(Obj::Container(n, at)) => {
                        if stack.len() >= MAX_PLIST_DEPTH {
                            return Err(format!("nesting deeper than {MAX_PLIST_DEPTH} levels"));
                        }
                        open[child] = true;
                        stack.push((child, 0, n, at, 0, 0));
                        continue;
                    }
                    Some(Obj::Leaf(len)) => (values[child], bytes[child]) = (1, len),
                    None => values[child] = 1,
                }
            }
            (values[child], bytes[child])
        };
        // Add to the parent object; abort early as soon as a sum is too large.
        if let Some(parent) = stack.last_mut() {
            parent.4 = parent.4.saturating_add(v);
            parent.5 = parent.5.saturating_add(b);
        }
        if let Some(e) = too_large(v, b).or_else(|| stack.last().and_then(|p| too_large(p.4, p.5)))
        {
            return Err(e);
        }
    }
    Ok(())
}

/// Parses a plist (binary or XML) and resolves NSKeyedArchiver archives.
pub fn parse_plist(data: &[u8]) -> Result<Value, ExtractError> {
    parse_counted(data).map(|(root, _)| root)
}

/// Like [`parse_plist`], with the entries of an encrypted keychain dump that did not open.
fn parse_counted(data: &[u8]) -> Result<(Value, crate::keychain_backup::Skipped), ExtractError> {
    let mut v = read_value(data).map_err(|e| ExtractError::format("plist", e))?;
    // Keychain dump with encrypted entries: read like the decrypted list.
    let mut skipped = Default::default();
    if let Some((flat, s)) = crate::keychain_backup::decode_counted(&v) {
        v = flat;
        skipped = s;
    }
    let tree = convert(&v);
    let mut budget = MAX_NODES;
    match resolve_archive(&tree, &mut budget) {
        Some(_) if budget == 0 => Err(ExtractError::format(
            "plist",
            format!("NSKeyedArchiver archive resolves to more than {MAX_NODES} values"),
        )),
        Some(resolved) => Ok((resolved, skipped)),
        None => Ok((tree, skipped)),
    }
}

pub fn convert(v: &plist::Value) -> Value {
    match v {
        plist::Value::Array(a) => Value::List(a.iter().map(convert).collect()),
        plist::Value::Dictionary(d) => {
            Value::Map(d.iter().map(|(k, v)| (k.clone(), convert(v))).collect())
        }
        plist::Value::Boolean(b) => Value::Bool(*b),
        plist::Value::Data(b) => Value::Bytes(b.clone()),
        plist::Value::Date(d) => {
            let st: std::time::SystemTime = (*d).into();
            let ns = match st.duration_since(std::time::UNIX_EPOCH) {
                Ok(x) => x.as_nanos() as i128,
                Err(e) => -(e.duration().as_nanos() as i128),
            };
            Value::Date(ns)
        }
        plist::Value::Real(f) => Value::Float(*f),
        plist::Value::Integer(i) => match i.as_signed() {
            Some(s) => Value::Int(s),
            None => i
                .as_unsigned()
                .map_or(Value::Null, |u| Value::Text(u.to_string())),
        },
        plist::Value::String(s) => Value::Text(s.clone()),
        plist::Value::Uid(u) => {
            let mut m = IndexMap::new();
            m.insert(
                "CF$UID".to_string(),
                Value::Int(i64::try_from(u.get()).unwrap_or(-1)),
            );
            Value::Map(m)
        }
        _ => Value::Null,
    }
}

const MAX_DEPTH: usize = 64;
/// Maximum number of values of a resolved archive (text and bytes count as one additional value
/// per 256 bytes). Objects may be referenced multiple times and are inserted at every position;
/// without a limit an archive with a few dozen objects (each referring several times to the
/// next) spans a tree with billions of nodes.
const MAX_NODES: usize = 4_000_000;

/// Resolves an NSKeyedArchiver archive into a normal tree; None if it is not one or if it
/// resolves to more than [`MAX_NODES`] values.
pub fn resolve_keyed_archive(root: &Value) -> Option<Value> {
    let mut budget = MAX_NODES;
    resolve_archive(root, &mut budget).filter(|_| budget > 0)
}

/// Like [`resolve_keyed_archive`]; if `budget` is 0 afterwards, the result is incomplete.
fn resolve_archive(root: &Value, budget: &mut usize) -> Option<Value> {
    let Value::Map(m) = root else { return None };
    match m.get("$archiver") {
        Some(Value::Text(a)) if a == "NSKeyedArchiver" => {}
        _ => return None,
    }
    let Some(Value::List(objects)) = m.get("$objects") else {
        return None;
    };
    let Some(Value::Map(top)) = m.get("$top") else {
        return None;
    };
    let mut out = IndexMap::new();
    for (k, v) in top {
        out.insert(k.clone(), resolve(v, objects, 0, &mut Vec::new(), budget));
    }
    if out.len() == 1
        && let Some(v) = out.get("root")
    {
        return Some(v.clone());
    }
    Some(Value::Map(out))
}

fn uid_of(v: &Value) -> Option<usize> {
    match v {
        Value::Map(m) if m.len() == 1 => match m.get("CF$UID") {
            Some(Value::Int(i)) => usize::try_from(*i).ok(),
            _ => None,
        },
        _ => None,
    }
}

fn resolve(
    v: &Value,
    objects: &[Value],
    depth: usize,
    stack: &mut Vec<usize>,
    budget: &mut usize,
) -> Value {
    if depth > MAX_DEPTH || *budget == 0 {
        return Value::Null;
    }
    *budget -= 1;
    if let Some(uid) = uid_of(v) {
        if stack.contains(&uid) {
            return Value::Text(format!("$ref:{uid}"));
        }
        let Some(obj) = objects.get(uid) else {
            return Value::Null;
        };
        if matches!(obj, Value::Text(s) if s == "$null") {
            return Value::Null;
        }
        stack.push(uid);
        let r = resolve_object(obj, objects, depth + 1, stack, budget);
        stack.pop();
        return r;
    }
    match v {
        Value::List(l) => Value::List(
            l.iter()
                .map(|x| resolve(x, objects, depth + 1, stack, budget))
                .collect(),
        ),
        Value::Map(m) => Value::Map(
            m.iter()
                .map(|(k, x)| (k.clone(), resolve(x, objects, depth + 1, stack, budget)))
                .collect(),
        ),
        other => {
            charge(budget, other);
            other.clone()
        }
    }
}

/// Text and bytes also count by size (one value per 256 bytes): otherwise even a large blob
/// referenced a thousand times would be copied a thousand times.
fn charge(budget: &mut usize, v: &Value) {
    let len = match v {
        Value::Text(s) => s.len(),
        Value::Bytes(b) => b.len(),
        _ => 0,
    };
    *budget = budget.saturating_sub(len / 256);
}

fn class_name(m: &IndexMap<String, Value>, objects: &[Value]) -> Option<String> {
    let uid = uid_of(m.get("$class")?)?;
    match objects.get(uid)? {
        Value::Map(c) => match c.get("$classname") {
            Some(Value::Text(s)) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn resolve_object(
    obj: &Value,
    objects: &[Value],
    depth: usize,
    stack: &mut Vec<usize>,
    budget: &mut usize,
) -> Value {
    let Value::Map(m) = obj else {
        return resolve(obj, objects, depth, stack, budget);
    };
    let class = class_name(m, objects);
    if let (Some(Value::List(keys)), Some(Value::List(vals))) =
        (m.get("NS.keys"), m.get("NS.objects"))
    {
        let mut out = IndexMap::new();
        for (k, v) in keys.iter().zip(vals.iter()) {
            let key = match resolve(k, objects, depth + 1, stack, budget) {
                Value::Text(s) => s,
                other => format!("{:?}", other.to_json()),
            };
            out.insert(key, resolve(v, objects, depth + 1, stack, budget));
        }
        return Value::Map(out);
    }
    if let Some(Value::List(vals)) = m.get("NS.objects") {
        return Value::List(
            vals.iter()
                .map(|v| resolve(v, objects, depth + 1, stack, budget))
                .collect(),
        );
    }
    if let Some(s) = m.get("NS.string") {
        return resolve(s, objects, depth + 1, stack, budget);
    }
    if let Some(nb @ Value::Bytes(b)) = m.get("NS.bytes") {
        charge(budget, nb);
        if class.as_deref().is_some_and(|c| c.contains("String")) {
            return Value::Text(String::from_utf8_lossy(b).into_owned());
        }
        return Value::Bytes(b.clone());
    }
    if let Some(d) = m.get("NS.data") {
        return resolve(d, objects, depth + 1, stack, budget);
    }
    if let Some(t) = m.get("NS.time") {
        let secs = match t {
            Value::Float(f) => Some(*f),
            Value::Int(i) => Some(*i as f64),
            _ => None,
        };
        // Not a point in time (NaN, outside year 1..9999): the object stays as it is.
        if let Some(ns) = secs.and_then(|s| crate::time::cocoa_date_ns(s, true)) {
            return Value::Date(ns);
        }
    }
    if let Some(rel) = m.get("NS.relative") {
        let base = m
            .get("NS.base")
            .map(|b| resolve(b, objects, depth + 1, stack, budget));
        let rel = resolve(rel, objects, depth + 1, stack, budget);
        return match (base, rel) {
            (Some(Value::Text(b)), Value::Text(r)) => Value::Text(format!("{b}{r}")),
            (_, r) => r,
        };
    }
    let mut out = IndexMap::new();
    for (k, v) in m {
        if k == "$class" {
            continue;
        }
        out.insert(k.clone(), resolve(v, objects, depth + 1, stack, budget));
    }
    if let Some(c) = class {
        out.insert("$class".to_string(), Value::Text(c));
    }
    Value::Map(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrepresentable_date_is_read_as_number() {
        let mut d = plist::Dictionary::new();
        d.insert("ok".into(), plist::Value::String("x".into()));
        d.insert("never".into(), plist::Value::Real(1.5));
        let mut b = Vec::new();
        plist::Value::Dictionary(d)
            .to_writer_binary(&mut b)
            .expect("test data");
        // Turn the real into a date holding f64::MAX.
        let pos = b
            .windows(9)
            .position(|w| w[0] == 0x23 && w[1..] == 1.5f64.to_be_bytes())
            .expect("test data");
        b[pos] = 0x33;
        b[pos + 1..pos + 9].copy_from_slice(&f64::MAX.to_be_bytes());
        let v = read_value(&b).expect("test data");
        let d = v.as_dictionary().expect("test data");
        assert_eq!(d["ok"].as_string(), Some("x"));
        assert_eq!(d["never"].as_real(), Some(f64::MAX));
    }

    #[test]
    fn xml_plist_and_dates() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>items</key><array>
<dict><key>name</key><string>a</string><key>when</key><date>2026-10-20T14:03:12Z</date></dict>
</array></dict></plist>"#;
        let v = parse_plist(xml).expect("plist");
        let rows = crate::value::select(&v, &crate::value::parse_path("$.items[*]").expect("p"));
        assert_eq!(rows.len(), 1);
        let when = crate::value::lookup(rows[0].value, None, None, "when").expect("when");
        assert_eq!(when, Value::Date(1_792_504_992 * 1_000_000_000));
    }

    /// Binary plist from objects with 1-byte references; the root is object 0.
    fn bplist(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut b = b"bplist00".to_vec();
        let mut offs = Vec::new();
        for o in objects {
            offs.push(b.len() as u16);
            b.extend(o);
        }
        let table = b.len() as u64;
        for o in &offs {
            b.extend(o.to_be_bytes());
        }
        b.extend([0u8; 6]);
        b.extend([2u8, 1u8]);
        b.extend((objects.len() as u64).to_be_bytes());
        b.extend(0u64.to_be_bytes());
        b.extend(table.to_be_bytes());
        b
    }

    #[test]
    fn shared_objects_do_not_multiply_without_bound() {
        // 40 arrays, each refers twice to the next; the last object is a number:
        // resolved, that would be 2^40 values from 200 bytes.
        let n = 40u8;
        let mut objs: Vec<Vec<u8>> = (0..n).map(|i| vec![0xA2, i + 1, i + 1]).collect();
        objs.push(vec![0x10, 0x07]);
        let err = parse_plist(&bplist(&objs)).expect_err("too many values");
        assert!(err.to_string().contains("multiply referenced"), "{err}");
        // The same shape on a small scale stays readable (multiple references are allowed).
        let mut objs: Vec<Vec<u8>> = (0..3u8).map(|i| vec![0xA2, i + 1, i + 1]).collect();
        objs.push(vec![0x10, 0x07]);
        let v = parse_plist(&bplist(&objs)).expect("small");
        assert_eq!(
            crate::value::lookup(&v, None, None, "$[1][0][1]"),
            Some(Value::Int(7))
        );
        // Cycle: object 1 refers to object 0.
        let cyc = bplist(&[vec![0xA1, 1], vec![0xA1, 0]]);
        assert!(parse_plist(&cyc).is_err());
        // The same in the resolved NSKeyedArchiver archive: each object refers twice to the
        // next (UIDs), 30 levels.
        let uid = |i: u64| plist::Value::Uid(plist::Uid::new(i));
        let mut objects = vec![plist::Value::String("$null".into())];
        for i in 1..=30u64 {
            let mut d = plist::Dictionary::new();
            d.insert(
                "NS.objects".into(),
                plist::Value::Array(vec![uid(i + 1), uid(i + 1)]),
            );
            objects.push(plist::Value::Dictionary(d));
        }
        objects.push(plist::Value::String("ende".into()));
        let mut root = plist::Dictionary::new();
        root.insert(
            "$archiver".into(),
            plist::Value::String("NSKeyedArchiver".into()),
        );
        root.insert("$objects".into(), plist::Value::Array(objects));
        let mut top = plist::Dictionary::new();
        top.insert("root".into(), uid(1));
        root.insert("$top".into(), plist::Value::Dictionary(top));
        let mut buf = Vec::new();
        plist::Value::Dictionary(root)
            .to_writer_binary(&mut buf)
            .expect("write");
        let err = parse_plist(&buf).expect_err("archive too large");
        assert!(err.to_string().contains("NSKeyedArchiver"), "{err}");
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_stack_overflow() {
        let n = 200_000;
        let xml = format!(
            "<plist version=\"1.0\">{}{}</plist>",
            "<array>".repeat(n),
            "</array>".repeat(n)
        );
        let err = parse_plist(xml.as_bytes()).expect_err("too deep");
        assert!(err.to_string().contains("nesting"), "{err}");
        let ascii = format!("{}{}", "(".repeat(n), ")".repeat(n));
        assert!(parse_plist(ascii.as_bytes()).is_err());
        // Binary: a chain of 200 arrays.
        let mut objs: Vec<Vec<u8>> = (0..200u8).map(|i| vec![0xA1, i + 1]).collect();
        objs.push(vec![0x10, 0x07]);
        let err = parse_plist(&bplist(&objs)).expect_err("too deep");
        assert!(err.to_string().contains("nesting"), "{err}");
        // Readable up to the limit.
        let ok = format!(
            "<plist version=\"1.0\">{}{}</plist>",
            "<array>".repeat(100),
            "</array>".repeat(100)
        );
        assert!(parse_plist(ok.as_bytes()).is_ok());
    }

    #[test]
    fn ns_time_that_is_no_time_stays_a_number() {
        let obj = |t: f64| {
            let mut date = IndexMap::new();
            date.insert("NS.time".to_string(), Value::Float(t));
            let mut top = IndexMap::new();
            top.insert("root".to_string(), {
                let mut u = IndexMap::new();
                u.insert("CF$UID".to_string(), Value::Int(1));
                Value::Map(u)
            });
            let mut root = IndexMap::new();
            root.insert(
                "$archiver".to_string(),
                Value::Text("NSKeyedArchiver".into()),
            );
            root.insert(
                "$objects".to_string(),
                Value::List(vec![Value::Text("$null".into()), Value::Map(date)]),
            );
            root.insert("$top".to_string(), Value::Map(top));
            resolve_keyed_archive(&Value::Map(root)).expect("archive")
        };
        assert_eq!(obj(0.0), Value::Date(978_307_200 * 1_000_000_000));
        // Before: NaN became 1970-01-01, 1e300 the largest i128.
        for bad in [f64::NAN, 1e300, -1e300] {
            assert!(matches!(obj(bad), Value::Map(_)), "{bad}");
        }
    }

    #[test]
    fn keyed_archive() {
        // root → NSDictionary {"k": "v", "n": NSDate}
        let mut objects = vec![plist::Value::String("$null".into())];
        let mut dict = plist::Dictionary::new();
        dict.insert(
            "NS.keys".into(),
            plist::Value::Array(vec![
                plist::Value::Uid(plist::Uid::new(2)),
                plist::Value::Uid(plist::Uid::new(4)),
            ]),
        );
        dict.insert(
            "NS.objects".into(),
            plist::Value::Array(vec![
                plist::Value::Uid(plist::Uid::new(3)),
                plist::Value::Uid(plist::Uid::new(5)),
            ]),
        );
        dict.insert("$class".into(), plist::Value::Uid(plist::Uid::new(6)));
        objects.push(plist::Value::Dictionary(dict));
        objects.push(plist::Value::String("k".into()));
        objects.push(plist::Value::String("v".into()));
        objects.push(plist::Value::String("n".into()));
        let mut date = plist::Dictionary::new();
        date.insert("NS.time".into(), plist::Value::Real(0.0));
        objects.push(plist::Value::Dictionary(date));
        let mut class = plist::Dictionary::new();
        class.insert(
            "$classname".into(),
            plist::Value::String("NSDictionary".into()),
        );
        objects.push(plist::Value::Dictionary(class));
        let mut root = plist::Dictionary::new();
        root.insert(
            "$archiver".into(),
            plist::Value::String("NSKeyedArchiver".into()),
        );
        root.insert("$objects".into(), plist::Value::Array(objects));
        let mut top = plist::Dictionary::new();
        top.insert("root".into(), plist::Value::Uid(plist::Uid::new(1)));
        root.insert("$top".into(), plist::Value::Dictionary(top));
        let mut buf = Vec::new();
        plist::Value::Dictionary(root)
            .to_writer_binary(&mut buf)
            .expect("write");
        let v = parse_plist(&buf).expect("parse");
        assert_eq!(
            crate::value::lookup(&v, None, None, "k"),
            Some(Value::Text("v".into()))
        );
        assert_eq!(
            crate::value::lookup(&v, None, None, "n"),
            Some(Value::Date(978_307_200 * 1_000_000_000))
        );
    }
}
