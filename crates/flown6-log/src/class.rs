//! Data classes per field (ADR 0090 §2).
//!
//! The class of a field is decided by the *type* of its value:
//!
//! - [`public`] accepts only [`PublicValue`]: numbers, booleans, durations, `&'static str`.
//! - [`tech`] accepts only [`TechnicalValue`]: everything public plus types that cannot carry
//!   case data by construction ([`CatalogId`], [`HexHash`], [`FileNo`], [`IoKind`],
//!   [`SourceLoc`], …). A runtime `String` is deliberately *not* technical.
//! - [`case`] accepts anything printable: paths, file names, examiner, serials.
//!
//! There is no constructor for contents of the evidence: they cannot be logged at all.

use std::borrow::Cow;
use std::fmt;
use std::time::Duration;

/// Data class of a field. Ordered: a sink with maximum class `Technical` accepts `Public` and
/// `Technical`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    Public,
    Technical,
    Case,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Public => "public",
            Class::Technical => "technical",
            Class::Case => "case",
        }
    }
}

/// A field value. Rendering only; the class travels with it in [`Classified`].
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    U64(u64),
    I64(i64),
    F64(f64),
    Bool(bool),
    Str(Cow<'static, str>),
}

impl Value {
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::U64(v) => serde_json::Value::from(*v),
            Value::I64(v) => serde_json::Value::from(*v),
            Value::F64(v) => serde_json::Number::from_f64(*v)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Value::Bool(v) => serde_json::Value::Bool(*v),
            Value::Str(s) => serde_json::Value::String(s.to_string()),
        }
    }
}

/// A value with its class; produced only by [`public`], [`tech`] and [`case`].
#[derive(Clone, Debug, PartialEq)]
pub struct Classified {
    pub class: Class,
    pub value: Value,
}

/// A named, classified field of an event or span.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: &'static str,
    pub class: Class,
    pub value: Value,
}

impl Field {
    pub fn new(name: &'static str, c: Classified) -> Self {
        Field {
            name,
            class: c.class,
            value: c.value,
        }
    }
}

/// Values that may appear anywhere, also in a public bug report.
pub trait PublicValue {
    fn into_value(self) -> Value;
}

/// Values that describe the program, never the case. See the module documentation.
pub trait TechnicalValue {
    fn into_value(self) -> Value;
}

macro_rules! public_ints {
    ($($t:ty => $v:ident),*) => {$(
        impl PublicValue for $t {
            #[allow(clippy::cast_lossless, clippy::cast_sign_loss, clippy::cast_possible_wrap)]
            fn into_value(self) -> Value { Value::$v(self as _) }
        }
        impl TechnicalValue for $t {
            fn into_value(self) -> Value { PublicValue::into_value(self) }
        }
    )*};
}
public_ints!(u8 => U64, u16 => U64, u32 => U64, u64 => U64, usize => U64,
             i8 => I64, i16 => I64, i32 => I64, i64 => I64, isize => I64,
             f32 => F64, f64 => F64);

impl PublicValue for bool {
    fn into_value(self) -> Value {
        Value::Bool(self)
    }
}
impl TechnicalValue for bool {
    fn into_value(self) -> Value {
        Value::Bool(self)
    }
}

/// Only string literals and other `'static` strings compiled into the program.
impl PublicValue for &'static str {
    fn into_value(self) -> Value {
        Value::Str(Cow::Borrowed(self))
    }
}
impl TechnicalValue for &'static str {
    fn into_value(self) -> Value {
        Value::Str(Cow::Borrowed(self))
    }
}

/// Durations in milliseconds.
impl PublicValue for Duration {
    fn into_value(self) -> Value {
        Value::U64(u64::try_from(self.as_millis()).unwrap_or(u64::MAX))
    }
}
impl TechnicalValue for Duration {
    fn into_value(self) -> Value {
        PublicValue::into_value(self)
    }
}

/// Public field (`public(env!("CARGO_PKG_VERSION"))`).
pub fn public(v: impl PublicValue) -> Classified {
    Classified {
        class: Class::Public,
        value: v.into_value(),
    }
}

/// Technical field (`tech(FileNo(17))`).
pub fn tech(v: impl TechnicalValue) -> Classified {
    Classified {
        class: Class::Technical,
        value: v.into_value(),
    }
}

/// Case field (`case(path.display())`): only records that belong to the case or the image keep
/// it; the diagnostic log and the ring buffer drop it.
pub fn case(v: impl fmt::Display) -> Classified {
    Classified {
        class: Class::Case,
        value: Value::Str(Cow::Owned(v.to_string())),
    }
}

/// Id of a description file of the catalog (`ios/com.atebits.Tweetie2/accounts`). The catalog
/// is public; an id never names a case, a device or a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogId(pub String);

impl TechnicalValue for CatalogId {
    fn into_value(self) -> Value {
        Value::Str(Cow::Owned(self.0))
    }
}
impl TechnicalValue for &CatalogId {
    fn into_value(self) -> Value {
        Value::Str(Cow::Owned(self.0.clone()))
    }
}

/// A hash rendered as lowercase hex (schema hash, catalog hash). Constructed from bytes only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HexHash(String);

impl HexHash {
    pub fn from_bytes(b: &[u8]) -> Self {
        use std::fmt::Write;
        let mut s = String::with_capacity(b.len() * 2);
        for x in b {
            let _ = write!(s, "{x:02x}");
        }
        HexHash(s)
    }
}

impl TechnicalValue for HexHash {
    fn into_value(self) -> Value {
        Value::Str(Cow::Owned(self.0))
    }
}

/// Run-local sequence number of a file (ADR 0090 §4): "file #17 of run R". The mapping to the real
/// path is written to the case only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileNo(pub u64);

impl TechnicalValue for FileNo {
    fn into_value(self) -> Value {
        Value::U64(self.0)
    }
}

/// Run-local sequence number of a volume or partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VolumeNo(pub u64);

impl TechnicalValue for VolumeNo {
    fn into_value(self) -> Value {
        Value::U64(self.0)
    }
}

/// Random id of a run, a case or a session (never derived from a name).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RandomId(pub u128);

impl RandomId {
    /// A new random id from the operating system's hasher seed, the time and a counter. Not for
    /// cryptography; only unique.
    pub fn new() -> Self {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let s = RandomState::new();
        let mut a = s.build_hasher();
        a.write_u64(N.fetch_add(1, Ordering::Relaxed));
        a.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        let hi = a.finish();
        let mut b = RandomState::new().build_hasher();
        b.write_u64(hi);
        b.write_u32(std::process::id());
        RandomId((u128::from(hi) << 64) | u128::from(b.finish()))
    }
}

impl Default for RandomId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for RandomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl TechnicalValue for RandomId {
    fn into_value(self) -> Value {
        Value::Str(Cow::Owned(self.to_string()))
    }
}

/// Kind of an I/O error (`NotFound`, `PermissionDenied`, …), never its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoKind(pub std::io::ErrorKind);

impl TechnicalValue for IoKind {
    fn into_value(self) -> Value {
        Value::Str(Cow::Owned(format!("{:?}", self.0)))
    }
}

/// A source location, normalised so that it never contains a user name or a build machine's
/// folders: `crates/flown6-engine/src/runner.rs`, `rusqlite-0.43.0/src/row.rs`,
/// `library/core/src/slice/index.rs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLoc {
    file: String,
    line: u32,
}

impl SourceLoc {
    pub fn new(file: &str, line: u32) -> Self {
        SourceLoc {
            file: normalise_source_path(file),
            line,
        }
    }

    pub fn file(&self) -> &str {
        &self.file
    }

    pub fn line(&self) -> u32 {
        self.line
    }
}

impl fmt::Display for SourceLoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.file, self.line)
    }
}

impl TechnicalValue for SourceLoc {
    fn into_value(self) -> Value {
        Value::Str(Cow::Owned(self.to_string()))
    }
}

fn normalise_source_path(file: &str) -> String {
    let p = file.replace('\\', "/");
    // Dependency from the registry: `…/registry/src/<index>/<crate-version>/src/x.rs`.
    if let Some(i) = p.find("/registry/src/") {
        let rest = &p[i + "/registry/src/".len()..];
        if let Some(j) = rest.find('/') {
            return rest[j + 1..].to_string();
        }
    }
    // Git dependency: `…/git/checkouts/<repo>-<hash>/<rev>/…`.
    if let Some(i) = p.find("/git/checkouts/") {
        let rest = &p[i + "/git/checkouts/".len()..];
        let mut parts = rest.splitn(3, '/');
        let _repo = parts.next();
        let _rev = parts.next();
        if let Some(tail) = parts.next() {
            return tail.to_string();
        }
    }
    // Standard library: `/rustc/<hash>/library/…`.
    if let Some(i) = p.find("/library/")
        && p.contains("/rustc/")
    {
        return p[i + 1..].to_string();
    }
    let absolute = p.starts_with('/') || p.as_bytes().get(1) == Some(&b':');
    if !absolute {
        return p;
    }
    // Absolute path inside a checkout of FLOW.
    for anchor in ["/crates/", "/desktop/", "/third_party/"] {
        if let Some(i) = p.rfind(anchor) {
            return p[i + 1..].to_string();
        }
    }
    // Anything else: the file name only.
    p.rsplit('/').next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_paths_lose_user_folders() {
        assert_eq!(
            normalise_source_path(
                r"C:\Users\Someone\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\rusqlite-0.43.0\src\row.rs"
            ),
            "rusqlite-0.43.0/src/row.rs"
        );
        assert_eq!(
            normalise_source_path("/rustc/abc123/library/core/src/slice/index.rs"),
            "library/core/src/slice/index.rs"
        );
        assert_eq!(
            normalise_source_path("/home/someone/FLOW/crates/flown6-engine/src/runner.rs"),
            "crates/flown6-engine/src/runner.rs"
        );
        assert_eq!(
            normalise_source_path("crates/flown6-engine/src/runner.rs"),
            "crates/flown6-engine/src/runner.rs"
        );
        assert_eq!(normalise_source_path("/home/someone/x/y.rs"), "y.rs");
    }

    #[test]
    fn hex_hash() {
        assert_eq!(
            HexHash::from_bytes(&[0, 15, 255]).into_value(),
            Value::Str("000fff".into())
        );
    }
}
