//! Common value model of all extractors and the JSONPath subset.
//!
//! Every source delivers rows as a tree of [`Value`]: SQLite a map column → value, plist/json/xml
//! the selected node, leveldb `{key, value}`, file the metadata. `from` is resolved relative to that.

use crate::proto::Proto;
use indexmap::IndexMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    /// Point in time from plist (`<date>`), as nanoseconds since 1970 UTC.
    Date(i128),
    List(Vec<Value>),
    Map(IndexMap<String, Value>),
    /// Protobuf without schema: the reading is chosen only by the field.
    Proto(crate::proto::Proto),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Int(_) => "integer",
            Value::Float(_) => "float",
            Value::Text(_) => "string",
            Value::Bytes(_) => "blob",
            Value::Date(_) => "date",
            Value::List(_) => "list",
            Value::Map(_) => "map",
            Value::Proto(Proto::Varint(_)) => "integer",
            Value::Proto(Proto::I64(_)) => "fixed64",
            Value::Proto(Proto::I32(_)) => "fixed32",
            Value::Proto(Proto::Len { .. }) => "blob",
        }
    }

    /// Conversion to JSON (bytes as `{"len","sha256"}`, date as ISO text).
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(i) => serde_json::Value::from(*i),
            Value::Float(f) => serde_json::Number::from_f64(*f)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
            Value::Text(s) => serde_json::Value::String(s.clone()),
            Value::Bytes(b) => blob_json(b),
            Value::Date(ns) => serde_json::Value::String(crate::time::format_iso(*ns)),
            Value::List(l) => serde_json::Value::Array(l.iter().map(Value::to_json).collect()),
            Value::Map(m) => {
                serde_json::Value::Object(m.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
            }
            // Non-decodable length fields with hex content (ADR 0010).
            Value::Proto(p) => p.to_json(),
        }
    }

    pub fn from_json(v: &serde_json::Value) -> Value {
        match v {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(*b),
            // Integers beyond `i64` as text (as with CBOR and plist): as `f64`, digits would be
            // silently lost (18446744073709551615 → 18446744073709552000).
            serde_json::Value::Number(n) => match (n.as_i64(), n.as_u64()) {
                (Some(i), _) => Value::Int(i),
                (None, Some(u)) => Value::Text(u.to_string()),
                (None, None) => n.as_f64().map_or(Value::Null, Value::Float),
            },
            serde_json::Value::String(s) => Value::Text(s.clone()),
            serde_json::Value::Array(a) => Value::List(a.iter().map(Value::from_json).collect()),
            serde_json::Value::Object(o) => Value::Map(
                o.iter()
                    .map(|(k, v)| (k.clone(), Value::from_json(v)))
                    .collect(),
            ),
        }
    }
}

pub fn blob_json(b: &[u8]) -> serde_json::Value {
    serde_json::json!({ "len": b.len(), "sha256": flown6_catalog::sha256_hex(b) })
}

/// A step of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Key(String),
    Index(usize),
    AllItems,
    AllValues,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid path `{0}`")]
pub struct PathError(pub String);

/// Parses `$.a.b[*].c`, `$["x y"][2].*` (with `$`) or relative paths `a.b[0]` (without `$`).
pub fn parse_path(p: &str) -> Result<Vec<Step>, PathError> {
    let err = || PathError(p.to_string());
    let s = p.trim();
    let s = s.strip_prefix('$').unwrap_or(s);
    if s == "." || s.is_empty() {
        return Ok(Vec::new());
    }
    let chars: Vec<char> = s.chars().collect();
    let mut steps = Vec::new();
    let mut i = 0;
    // A relative path may start without a leading dot.
    let mut expect_name = !matches!(chars.first(), Some('.') | Some('['));
    while i < chars.len() || expect_name {
        if expect_name {
            let start = i;
            while i < chars.len() && chars[i] != '.' && chars[i] != '[' {
                i += 1;
            }
            let name: String = chars[start..i].iter().collect();
            if name.is_empty() {
                return Err(err());
            }
            steps.push(if name == "*" {
                Step::AllValues
            } else {
                Step::Key(name)
            });
            expect_name = false;
            continue;
        }
        match chars[i] {
            '.' => {
                i += 1;
                expect_name = true;
            }
            '[' => {
                let close = chars[i..]
                    .iter()
                    .position(|c| *c == ']')
                    .map(|x| x + i)
                    .ok_or_else(err)?;
                let inner: String = chars[i + 1..close].iter().collect();
                if inner == "*" {
                    steps.push(Step::AllItems);
                } else if let Some(q) = inner.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
                    steps.push(Step::Key(q.to_string()));
                } else if let Some(q) = inner.strip_prefix('\'').and_then(|x| x.strip_suffix('\''))
                {
                    steps.push(Step::Key(q.to_string()));
                } else {
                    steps.push(Step::Index(inner.parse().map_err(|_| err())?));
                }
                i = close + 1;
            }
            _ => return Err(err()),
        }
    }
    Ok(steps)
}

/// A selected node with its location.
#[derive(Debug, Clone)]
pub struct Selected<'a> {
    pub value: &'a Value,
    /// Canonical path, e.g. `$.items[3]` or `$["a b"].c` – becomes `source_ref`.
    pub path: String,
    pub key: Option<String>,
    pub index: Option<usize>,
}

fn push_key(path: &str, k: &str) -> String {
    if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        format!("{path}.{k}")
    } else {
        format!("{path}[{}]", serde_json::Value::String(k.to_string()))
    }
}

/// Selects all nodes that the (absolute) path hits, in document order.
pub fn select<'a>(root: &'a Value, steps: &[Step]) -> Vec<Selected<'a>> {
    let mut cur = vec![Selected {
        value: root,
        path: "$".to_string(),
        key: None,
        index: None,
    }];
    for step in steps {
        let mut next = Vec::new();
        for s in cur {
            match (step, s.value) {
                (Step::Key(k), Value::Map(m)) => {
                    if let Some(v) = m.get(k) {
                        next.push(Selected {
                            value: v,
                            path: push_key(&s.path, k),
                            key: Some(k.clone()),
                            index: None,
                        });
                    }
                }
                (Step::Index(i), Value::List(l)) => {
                    if let Some(v) = l.get(*i) {
                        next.push(Selected {
                            value: v,
                            path: format!("{}[{i}]", s.path),
                            key: None,
                            index: Some(*i),
                        });
                    }
                }
                (Step::AllItems, Value::List(l)) => {
                    for (i, v) in l.iter().enumerate() {
                        next.push(Selected {
                            value: v,
                            path: format!("{}[{i}]", s.path),
                            key: None,
                            index: Some(i),
                        });
                    }
                }
                (Step::AllValues, Value::Map(m)) => {
                    for (k, v) in m {
                        next.push(Selected {
                            value: v,
                            path: push_key(&s.path, k),
                            key: Some(k.clone()),
                            index: None,
                        });
                    }
                }
                (Step::AllValues, Value::List(l)) => {
                    for (i, v) in l.iter().enumerate() {
                        next.push(Selected {
                            value: v,
                            path: format!("{}[{i}]", s.path),
                            key: None,
                            index: Some(i),
                        });
                    }
                }
                // Protobuf: field numbers like keys; a field occurring once can also be read as a
                // list, so that `field[*]` does not depend on how often it occurs.
                (
                    Step::Key(k),
                    Value::Proto(Proto::Len {
                        fields: Some(f), ..
                    }),
                ) => {
                    if let Some(v) = f.get(k) {
                        next.push(Selected {
                            value: v,
                            path: push_key(&s.path, k),
                            key: Some(k.clone()),
                            index: None,
                        });
                    }
                }
                (
                    Step::AllValues,
                    Value::Proto(Proto::Len {
                        fields: Some(f), ..
                    }),
                ) => {
                    for (k, v) in f {
                        next.push(Selected {
                            value: v,
                            path: push_key(&s.path, k),
                            key: Some(k.clone()),
                            index: None,
                        });
                    }
                }
                (Step::AllItems | Step::Index(0), Value::Proto(_)) => {
                    next.push(Selected {
                        value: s.value,
                        path: format!("{}[0]", s.path),
                        key: None,
                        index: Some(0),
                    });
                }
                _ => {}
            }
        }
        cur = next;
    }
    cur
}

/// Parsed `from` paths per thread: `lookup` runs for every row and field, the paths repeat
/// (one per field of a description). Invalid paths are cached as `None`. Bounded: a full
/// cache is cleared (paths come from descriptions, a handful per run).
const PATH_CACHE_MAX: usize = 4096;

thread_local! {
    static PATHS: std::cell::RefCell<std::collections::HashMap<String, Option<std::rc::Rc<[Step]>>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// [`parse_path`] through the per-thread cache; `None` for an invalid path.
fn cached_path(from: &str) -> Option<std::rc::Rc<[Step]>> {
    PATHS.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(hit) = c.get(from) {
            return hit.clone();
        }
        if c.len() >= PATH_CACHE_MAX {
            c.clear();
        }
        let steps = parse_path(from).ok().map(std::rc::Rc::<[Step]>::from);
        c.insert(from.to_string(), steps.clone());
        steps
    })
}

/// Resolves a `from` relative to the row node. Map keys named exactly `from`
/// win over the path interpretation (SQLite column names with a dot).
pub fn lookup(row: &Value, key: Option<&str>, index: Option<usize>, from: &str) -> Option<Value> {
    match from {
        "$key" => return key.map(|k| Value::Text(k.to_string())),
        "$index" => return index.map(|i| Value::Int(i as i64)),
        "." => return Some(row.clone()),
        _ => {}
    }
    if let Value::Map(m) = row
        && let Some(v) = m.get(from)
    {
        return Some(v.clone());
    }
    let steps = cached_path(from)?;
    if steps
        .iter()
        .any(|s| matches!(s, Step::AllItems | Step::AllValues))
    {
        let all: Vec<Value> = select(row, &steps)
            .into_iter()
            .map(|s| s.value.clone())
            .collect();
        return Some(Value::List(all));
    }
    select(row, &steps)
        .into_iter()
        .next()
        .map(|s| s.value.clone())
}

/// Test helper for hardening: damaged variants of a valid input (truncation at many
/// places, bit flips with a fixed seed, zeroed and 0xFF areas, length fields set to 0/u32::MAX).
#[cfg(test)]
pub(crate) fn corrupt_variants(seed: &[u8], n: usize) -> Vec<Vec<u8>> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ seed.len() as u64;
    let mut rnd = move |m: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if m == 0 { 0 } else { (x % m as u64) as usize }
    };
    let len = seed.len();
    let mut out: Vec<Vec<u8>> = (0..len.min(64))
        .map(|i| seed[..len * i / len.min(64)].to_vec())
        .collect();
    for _ in 0..n {
        let mut m = seed.to_vec();
        if m.is_empty() {
            break;
        }
        let a = rnd(m.len());
        let b = (a + 1 + rnd(32)).min(m.len());
        match rnd(4) {
            0 => {
                for _ in 0..1 + rnd(6) {
                    let i = rnd(m.len());
                    m[i] ^= 1 << rnd(8);
                }
            }
            1 => m[a..b].fill(0),
            2 => m[a..b].fill(0xFF),
            _ => {
                let v = [0u32, u32::MAX, 0x7FFF_FFFF, 0x8000][rnd(4)].to_le_bytes();
                for (k, byte) in v.iter().enumerate() {
                    if let Some(t) = m.get_mut(a + k) {
                        *t = *byte;
                    }
                }
            }
        }
        out.push(m);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Value {
        Value::from_json(&serde_json::json!({
            "items": [{"id": 1, "meta": {"t": "a"}}, {"id": 2, "meta": {"t": "b"}}],
            "dict": {"k1": {"v": 1}, "k 2": {"v": 2}}
        }))
    }

    /// The path cache does not change results: repeated lookups (valid, wildcard, invalid)
    /// give the same as parsing afresh.
    #[test]
    fn cached_lookup_matches_fresh_parse() {
        let t = tree();
        let fresh = |from: &str| {
            let steps = parse_path(from).ok()?;
            let all: Vec<Value> = select(&t, &steps)
                .into_iter()
                .map(|s| s.value.clone())
                .collect();
            if steps
                .iter()
                .any(|s| matches!(s, Step::AllItems | Step::AllValues))
            {
                Some(Value::List(all))
            } else {
                all.into_iter().next()
            }
        };
        for _ in 0..3 {
            for from in [
                "items[1].id",
                "items[*].meta.t",
                "dict[\"k 2\"].v",
                "a[",
                "dict.*.v",
            ] {
                assert_eq!(lookup(&t, None, None, from), fresh(from), "{from}");
            }
        }
        assert_eq!(lookup(&t, None, None, "a["), None);
    }

    /// Micro-benchmark for the path cache (run with `--ignored --nocapture`).
    #[test]
    #[ignore]
    fn bench_lookup_path_cache() {
        let t = tree();
        let fields = [
            "items[1].id",
            "items[0].meta.t",
            "dict[\"k 2\"].v",
            "dict.k1.v",
        ];
        let n = 200_000;
        let start = std::time::Instant::now();
        for _ in 0..n {
            for f in fields {
                let steps = parse_path(f).expect("p");
                std::hint::black_box(
                    select(&t, &steps)
                        .into_iter()
                        .next()
                        .map(|s| s.value.clone()),
                );
            }
        }
        let uncached = start.elapsed();
        let start = std::time::Instant::now();
        for _ in 0..n {
            for f in fields {
                std::hint::black_box(lookup(&t, None, None, f));
            }
        }
        eprintln!("uncached {uncached:?}, cached {:?}", start.elapsed());
    }

    #[test]
    fn parses_paths() {
        assert_eq!(
            parse_path("$.a.b[*].c").expect("p"),
            vec![
                Step::Key("a".into()),
                Step::Key("b".into()),
                Step::AllItems,
                Step::Key("c".into())
            ]
        );
        assert_eq!(
            parse_path("a[0]").expect("p"),
            vec![Step::Key("a".into()), Step::Index(0)]
        );
        assert_eq!(
            parse_path("$[\"x y\"].*").expect("p"),
            vec![Step::Key("x y".into()), Step::AllValues]
        );
        assert_eq!(
            parse_path("@name").expect("p"),
            vec![Step::Key("@name".into())]
        );
        assert_eq!(
            parse_path("#text").expect("p"),
            vec![Step::Key("#text".into())]
        );
        assert!(parse_path("$.a[").is_err());
        assert!(parse_path("$.a..b").is_err());
    }

    #[test]
    fn json_integers_beyond_i64_keep_their_digits() {
        let j: serde_json::Value =
            serde_json::from_str("[18446744073709551615, 9223372036854775807, -1, 1.5]")
                .expect("json");
        assert_eq!(
            Value::from_json(&j),
            Value::List(vec![
                Value::Text("18446744073709551615".into()),
                Value::Int(i64::MAX),
                Value::Int(-1),
                Value::Float(1.5),
            ])
        );
    }

    #[test]
    fn selects_and_looks_up() {
        let t = tree();
        let rows = select(&t, &parse_path("$.items[*]").expect("p"));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].path, "$.items[1]");
        assert_eq!(
            lookup(
                rows[1].value,
                rows[1].key.as_deref(),
                rows[1].index,
                "meta.t"
            ),
            Some(Value::Text("b".into()))
        );
        assert_eq!(
            lookup(rows[1].value, None, rows[1].index, "$index"),
            Some(Value::Int(1))
        );
        let d = select(&t, &parse_path("$.dict.*").expect("p"));
        assert_eq!(d[1].path, "$.dict[\"k 2\"]");
        assert_eq!(
            lookup(d[1].value, d[1].key.as_deref(), None, "$key"),
            Some(Value::Text("k 2".into()))
        );
    }
}
