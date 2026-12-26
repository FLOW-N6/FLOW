//! Redactor (safety rule 3): type-preserving replacement of content before a model sees it
//! or before it leaves the device as a level-1 verification package.
//!
//! - Email → `user<n>@example.org` (n per distinct address, in order of appearance)
//! - Phone number → same length, test prefix `+999`, separators at the same position
//! - Free text → placeholder of the same length and the same script (Latin → Latin, Cyrillic →
//!   Cyrillic, CJK → CJK …); spaces and punctuation stay in place
//! - Coordinates → a point of the test rectangle (latitude 0..1, longitude 0..1) that says nothing
//!   about the real one: neither neighbourhood nor order nor precision remain, only equality
//! - Numbers and timestamps → only as a value range (minimum, maximum, one example), see [`RangeStat`];
//!   phone and device numbers stored as numbers (by the name of the field) → test prefix `999`
//! - Blobs → never the content, only length and the first 8 bytes as hex
//!
//! Not reversible: every replacement depends on the input value and on a random [`Secret`] of the
//! run, which exists only in memory. Without it nobody can try all phone numbers or a grid of
//! coordinates and compare. Within a run equal values get equal replacements, so joins stay
//! intact; two runs give different replacements. If the algorithm changes, [`REDACTOR_VERSION`]
//! goes up.

use crate::proto::{Proto, printable};
use crate::value::Value;
use flown6_catalog::pii::{TEST_PHONE_PREFIX, scan_text};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// Redactor version; recorded in every verification package (`manifest.json`) and in every sample.
pub const REDACTOR_VERSION: &str = "3";

/// Secret of a redaction run: random, only in memory, never stored, logged or output (no
/// `Serialize`, `Debug` hides it). Clones belong to the same run and share the numbering of the
/// email addresses, so `user3@example.org` is the same address in every file of the run.
#[derive(Clone)]
pub struct Secret {
    key: [u8; 32],
    emails: Arc<Mutex<HashMap<String, usize>>>,
}

impl Secret {
    /// A new run. Without random numbers from the operating system there is no redaction: a
    /// predictable replacement would look safe and not be.
    pub fn random() -> Secret {
        match flown6_case::os_random() {
            Ok(key) => Secret::with_key(key),
            Err(e) => panic!("redaction needs random numbers from the operating system: {e}"),
        }
    }

    /// Fixed secret, for tests of this crate only.
    #[cfg(test)]
    pub(crate) fn fixed(b: u8) -> Secret {
        Secret::with_key([b; 32])
    }

    fn with_key(key: [u8; 32]) -> Secret {
        Secret {
            key,
            emails: Arc::default(),
        }
    }

    /// Number of an email address in this run, in the order of first occurrence.
    fn email_number(&self, address: &str) -> usize {
        let mut m = self.emails.lock().unwrap_or_else(|p| p.into_inner());
        let next = m.len() + 1;
        *m.entry(address.to_string()).or_insert(next)
    }
}

impl Default for Secret {
    fn default() -> Secret {
        Secret::random()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// Random stream from SHA-256 over the secret of the run and `parts`: the same for the same parts
/// within a run, unpredictable without the secret.
pub struct Rng {
    seed: [u8; 32],
    block: [u8; 32],
    pos: usize,
    counter: u64,
}

impl Rng {
    pub fn new(secret: &Secret, parts: &[&[u8]]) -> Rng {
        let mut h = Sha256::new();
        h.update(b"flown6-redactor-");
        h.update(REDACTOR_VERSION.as_bytes());
        h.update(secret.key);
        for p in parts {
            h.update((p.len() as u64).to_le_bytes());
            h.update(p);
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&h.finalize());
        Rng {
            seed,
            block: [0; 32],
            pos: 32,
            counter: 0,
        }
    }

    fn refill(&mut self) {
        let mut h = Sha256::new();
        h.update(self.seed);
        h.update(self.counter.to_le_bytes());
        self.block.copy_from_slice(&h.finalize());
        self.counter += 1;
        self.pos = 0;
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut out = [0u8; 8];
        for b in &mut out {
            if self.pos >= 32 {
                self.refill();
            }
            *b = self.block[self.pos];
            self.pos += 1;
        }
        u64::from_le_bytes(out)
    }

    /// Uniformly distributed in `0..n` (n = 0 → 0).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }

    /// Uniformly distributed in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn pick(&mut self, chars: &[char]) -> char {
        chars[self.below(chars.len() as u64) as usize]
    }

    pub fn byte(&mut self) -> u8 {
        (self.next_u64() & 0xff) as u8
    }
}

/// Class of a text value; determines how it is replaced or synthesized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextClass {
    Empty,
    Email,
    Phone,
    Url,
    Uuid,
    Hex,
    Digits,
    IsoDate,
    Path,
    Free,
}

pub fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.contains('@') || !domain.contains('.') {
        return false;
    }
    let ok_local = local
        .chars()
        .all(|c| c.is_alphanumeric() || "._%+-".contains(c));
    let ok_domain = domain
        .chars()
        .all(|c| c.is_alphanumeric() || c == '.' || c == '-');
    let tld = domain.rsplit('.').next().unwrap_or("");
    ok_local && ok_domain && tld.len() >= 2 && tld.chars().all(char::is_alphabetic)
}

fn digit_count(s: &str) -> usize {
    s.chars().filter(char::is_ascii_digit).count()
}

pub fn is_phone(s: &str) -> bool {
    let t = s.trim();
    let digits = digit_count(t);
    if !(7..=15).contains(&digits)
        || !t
            .chars()
            .all(|c| c.is_ascii_digit() || " +-().".contains(c))
    {
        return false;
    }
    let plus_ok = t.starts_with('+') && t.matches('+').count() == 1;
    let has_sep = t.chars().any(|c| " -()".contains(c));
    (plus_ok || (has_sep && !t.contains('+')))
        && t.chars()
            .next()
            .is_some_and(|c| c == '+' || c == '(' || c.is_ascii_digit())
}

fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

pub fn classify(s: &str) -> TextClass {
    if s.is_empty() {
        return TextClass::Empty;
    }
    let t = s.trim();
    if is_email(t) {
        return TextClass::Email;
    }
    let lower = t.to_ascii_lowercase();
    if ["http://", "https://", "ftp://", "www."]
        .iter()
        .any(|p| lower.starts_with(p))
        && !t.contains(char::is_whitespace)
    {
        return TextClass::Url;
    }
    if is_uuid(t) {
        return TextClass::Uuid;
    }
    if t.chars().all(|c| c.is_ascii_digit()) {
        return TextClass::Digits;
    }
    if is_phone(t) {
        return TextClass::Phone;
    }
    if t.len() >= 16 && t.chars().all(|c| c.is_ascii_hexdigit()) {
        return TextClass::Hex;
    }
    if t.len() >= 10
        && t.as_bytes()[..4].iter().all(u8::is_ascii_digit)
        && crate::time::parse_iso(t).is_ok()
    {
        return TextClass::IsoDate;
    }
    if !t.contains(char::is_whitespace) && t.len() < 260 && (t.contains('/') || has_extension(t)) {
        return TextClass::Path;
    }
    TextClass::Free
}

fn has_extension(t: &str) -> bool {
    match t.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && (1..=5).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

const LOWER: &[char] = &[
    'a', 'e', 'i', 'o', 'u', 'l', 'r', 'm', 's', 't', 'n', 'p', 'd', 'c', 'q', 'v', 'b', 'g',
];
const LATIN1_LOWER: &[char] = &[
    'à', 'á', 'â', 'ä', 'ç', 'è', 'é', 'ê', 'ë', 'ì', 'í', 'î', 'ï', 'ñ', 'ò', 'ó', 'ô', 'ö', 'ù',
    'ú', 'û', 'ü',
];

/// Replaces a character with a random character of the same class and script.
fn scramble_char(c: char, rng: &mut Rng) -> char {
    let range = |lo: u32, hi: u32, rng: &mut Rng| {
        char::from_u32(lo + rng.below(u64::from(hi - lo + 1)) as u32).unwrap_or('x')
    };
    match c {
        'a'..='z' => rng.pick(LOWER),
        'A'..='Z' => rng.pick(LOWER).to_ascii_uppercase(),
        '0'..='9' => char::from(b'0' + rng.below(10) as u8),
        c if c.is_ascii() => c,
        c if LATIN1_LOWER.contains(&c) => rng.pick(LATIN1_LOWER),
        'À'..='Ö' | 'Ø'..='Þ' => rng.pick(LATIN1_LOWER).to_uppercase().next().unwrap_or('X'),
        'ß'..='ÿ' => rng.pick(LATIN1_LOWER),
        '\u{0410}'..='\u{042F}' => range(0x0410, 0x042F, rng),
        '\u{0430}'..='\u{044F}' => range(0x0430, 0x044F, rng),
        '\u{0391}'..='\u{03A9}' => range(0x0391, 0x03A9, rng),
        '\u{03B1}'..='\u{03C9}' => range(0x03B1, 0x03C9, rng),
        '\u{0621}'..='\u{064A}' => range(0x0621, 0x063A, rng),
        '\u{05D0}'..='\u{05EA}' => range(0x05D0, 0x05EA, rng),
        '\u{0915}'..='\u{0939}' => range(0x0915, 0x0939, rng),
        '\u{0E01}'..='\u{0E2E}' => range(0x0E01, 0x0E2E, rng),
        '\u{3041}'..='\u{3096}' => range(0x3041, 0x3096, rng),
        '\u{30A1}'..='\u{30FA}' => range(0x30A1, 0x30FA, rng),
        '\u{4E00}'..='\u{9FA5}' => range(0x4E00, 0x9FA5, rng),
        '\u{AC00}'..='\u{D7A3}' => range(0xAC00, 0xD7A3, rng),
        c if c.is_alphabetic() => {
            if c.is_uppercase() {
                'X'
            } else {
                'x'
            }
        }
        c if c.is_numeric() => '0',
        c => c,
    }
}

/// Character-wise replacement; decimals with ≥ 4 fractional digits are set to `0…` so that a
/// coordinate in the text does not turn into a new, random real coordinate.
pub fn scramble(s: &str, rng: &mut Rng) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<char> = chars.iter().map(|c| scramble_char(*c, rng)).collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit()
            || (chars[i] == '-' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j < chars.len() && chars[j] == '.' {
                let mut k = j + 1;
                while k < chars.len() && chars[k].is_ascii_digit() {
                    k += 1;
                }
                if k - j > 4 {
                    for o in &mut out[start..j] {
                        *o = '0';
                    }
                }
                i = k;
                continue;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out.into_iter().collect()
}

/// Phone number of the same length with test prefix `+999`; separators stay in place.
pub fn fake_phone(s: &str, rng: &mut Rng) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < TEST_PHONE_PREFIX.len() + 4 {
        let digits: String = (0..4)
            .map(|_| char::from(b'0' + rng.below(10) as u8))
            .collect();
        return format!("{TEST_PHONE_PREFIX}{digits}");
    }
    let mut out: String = TEST_PHONE_PREFIX.to_string();
    for c in &chars[TEST_PHONE_PREFIX.len()..] {
        out.push(if c.is_ascii_digit() || *c == '+' {
            char::from(b'0' + rng.below(10) as u8)
        } else {
            *c
        });
    }
    out
}

/// Redactor state: secret of the run and memo (same value → same replacement).
#[derive(Default)]
pub struct Redactor {
    secret: Secret,
    memo: HashMap<String, String>,
}

impl Redactor {
    pub fn new() -> Redactor {
        Redactor::default()
    }

    /// Redactor of a run that has several (one per file).
    pub fn with_secret(secret: &Secret) -> Redactor {
        Redactor {
            secret: secret.clone(),
            memo: HashMap::new(),
        }
    }

    /// Empty value ranges of the same run.
    pub fn ranges(&self) -> Ranges {
        Ranges(BTreeMap::new(), self.secret.clone())
    }

    pub fn email(&mut self, original: &str) -> String {
        let key = original.trim().to_lowercase();
        format!("user{}@example.org", self.secret.email_number(&key))
    }

    /// Type-preserving replacement of a text value (same length except for emails).
    pub fn text(&mut self, s: &str) -> String {
        if let Some(v) = self.memo.get(s) {
            return v.clone();
        }
        let out = self.text_uncached(s);
        self.memo.insert(s.to_string(), out.clone());
        out
    }

    fn text_uncached(&mut self, s: &str) -> String {
        match classify(s) {
            TextClass::Empty => String::new(),
            TextClass::Email => self.email(s),
            TextClass::Phone => {
                fake_phone(s, &mut Rng::new(&self.secret, &[b"phone", s.as_bytes()]))
            }
            _ => {
                // Free text: email and phone tokens individually, the rest character by character.
                let mut out = String::with_capacity(s.len());
                for (attempt, _) in (0..8u8).enumerate() {
                    out.clear();
                    let mut rng =
                        Rng::new(&self.secret, &[b"text", s.as_bytes(), &[attempt as u8]]);
                    for (i, tok) in s.split(' ').enumerate() {
                        if i > 0 {
                            out.push(' ');
                        }
                        let core = tok.trim_matches(|c: char| ",;:!?()[]<>\"'".contains(c));
                        if !core.is_empty() && is_email(core) {
                            let rep = self.email(core);
                            out.push_str(&tok.replacen(core, &rep, 1));
                        } else if core.starts_with('+') && is_phone(core) {
                            out.push_str(&tok.replacen(core, &fake_phone(core, &mut rng), 1));
                        } else {
                            out.push_str(&scramble(tok, &mut rng));
                        }
                    }
                    if out != s && scan_text(&out, "").is_empty() {
                        return out;
                    }
                }
                s.chars()
                    .map(|c| if c.is_alphanumeric() { 'x' } else { c })
                    .collect()
            }
        }
    }

    /// Keys in tree structures: identifiers stay (structure), everything else is replaced.
    pub fn key(&mut self, k: &str) -> String {
        if is_identifier(k) {
            k.to_string()
        } else {
            self.text(k)
        }
    }

    /// Redacts a value for a sample. Numbers are replaced by `<int>`/`<float>` and collected as a
    /// value range under `path` in `ranges`.
    pub fn value(&mut self, v: &Value, path: &str, ranges: &mut Ranges) -> serde_json::Value {
        match v {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(i) => {
                ranges.add(path, *i as f64, true);
                serde_json::Value::String("<int>".into())
            }
            Value::Float(f) => {
                ranges.add(path, *f, false);
                serde_json::Value::String("<float>".into())
            }
            Value::Text(s) => serde_json::Value::String(self.text(s)),
            Value::Bytes(b) => blob_summary(b),
            Value::Proto(p) => self.proto(p, path, ranges),
            Value::Date(ns) => {
                ranges.add(path, *ns as f64 / 1e9, false);
                serde_json::Value::String("<date>".into())
            }
            Value::List(l) => {
                let p = format!("{path}[*]");
                serde_json::Value::Array(l.iter().map(|x| self.value(x, &p, ranges)).collect())
            }
            Value::Map(m) => {
                let mut o = serde_json::Map::new();
                for (k, x) in m {
                    let rk = self.key(k);
                    let p = if path.is_empty() {
                        rk.clone()
                    } else {
                        format!("{path}.{rk}")
                    };
                    o.insert(rk, self.value(x, &p, ranges));
                }
                serde_json::Value::Object(o)
            }
        }
    }
}

impl Redactor {
    /// Field numbers are structure and stay; the meaning of the values is unknown, so unnamed
    /// floats count as possible coordinates, and the integer reading of the same bits is not
    /// shown (it would reveal the value).
    fn proto(&mut self, p: &Proto, path: &str, ranges: &mut Ranges) -> serde_json::Value {
        let mut fixed = |float: f64, int: f64| {
            if float == 0.0 || (float.is_finite() && (1e-6..1e15).contains(&float.abs())) {
                ranges.add_unnamed_float(path, float);
            } else {
                ranges.add(path, int, true);
            }
            serde_json::Value::String("<fixed>".into())
        };
        match p {
            Proto::Varint(v) => {
                ranges.add(path, *v as i64 as f64, true);
                serde_json::Value::String("<int>".into())
            }
            Proto::I64(v) => fixed(f64::from_bits(*v), *v as i64 as f64),
            Proto::I32(v) => fixed(f64::from(f32::from_bits(*v)), f64::from(*v as i32)),
            Proto::Len { bytes, fields } => match (printable(bytes), fields) {
                (Some(s), _) => serde_json::Value::String(self.text(s)),
                (None, Some(f)) => serde_json::Value::Object(
                    f.iter()
                        .map(|(k, x)| (k.clone(), self.value(x, &format!("{path}.{k}"), ranges)))
                        .collect(),
                ),
                (None, None) => blob_summary(bytes),
            },
        }
    }
}

pub fn is_identifier(k: &str) -> bool {
    let mut cs = k.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || "_$@#".contains(c))
        && cs.all(|c| c.is_ascii_alphanumeric() || "_.$:-".contains(c))
        && k.len() <= 64
        && !is_email(k)
        && longest_digit_run(k) < 5
}

/// Longest run of digits: keys like `name-12345678` contain identifiers, not structure.
fn longest_digit_run(s: &str) -> usize {
    s.split(|c: char| !c.is_ascii_digit())
        .map(str::len)
        .max()
        .unwrap_or(0)
}

/// Blob for model and sample: never the content, only length and the first 8 bytes as hex.
pub fn blob_summary(b: &[u8]) -> serde_json::Value {
    serde_json::json!({ "blob_len": b.len(), "head_hex": flown6_catalog::hex(&b[..b.len().min(8)]) })
}

/// Value range of a column or path: minimum, maximum, one example.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct RangeStat {
    pub count: u64,
    pub min: serde_json::Value,
    pub max: serde_json::Value,
    pub example: serde_json::Value,
    /// Set when the values are coordinates: they are replaced by points of the test rectangle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_to_test_rect: Option<&'static str>,
    /// Set when phone or device numbers are replaced by numbers of the test prefix 999.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub test_numbers: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(transparent)]
pub struct Ranges(pub BTreeMap<String, RangeStat>, #[serde(skip)] Secret);

fn num_json(v: f64, int: bool) -> serde_json::Value {
    if int && v.fract() == 0.0 && v.abs() < 9.0e15 {
        serde_json::Value::from(v as i64)
    } else {
        serde_json::Number::from_f64(v).map_or(serde_json::Value::Null, serde_json::Value::Number)
    }
}

/// Axis of a coordinate column, by its name.
pub fn coordinate_axis(name: &str) -> Option<&'static str> {
    let n = name
        .rsplit(['.', '['])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    if n == "lat" || n.contains("latitude") || n.ends_with("_lat") || n.starts_with("lat_") {
        Some("lat")
    } else if n == "lon"
        || n == "lng"
        || n.contains("longitude")
        || n.ends_with("_lon")
        || n.ends_with("_lng")
        || n.starts_with("lon_")
    {
        Some("lon")
    } else {
        None
    }
}

/// Point of the test rectangle for a coordinate: random per value and run, six decimals whatever
/// the original had, away from the edges. Equal coordinates give equal points, nothing else of the
/// original is left.
pub fn to_test_rect(secret: &Secret, axis: &str, v: f64) -> f64 {
    let bits = if v == 0.0 { 0 } else { v.to_bits() };
    let mut rng = Rng::new(
        secret,
        &[b"coordinate", axis.as_bytes(), &bits.to_le_bytes()],
    );
    (50_000 + rng.below(900_000)) as f64 / 1e6
}

/// Does a column or field hold phone numbers or other subscriber and device numbers, by its name?
/// Names of times (`phone_ts`) do not count.
pub fn is_number_name(name: &str) -> bool {
    let n = name.trim_end_matches(|c: char| "[]*0123456789".contains(c));
    let n = n.rsplit('.').next().unwrap_or(n).to_ascii_lowercase();
    let word = |list: &[&str]| {
        n.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| list.contains(&w))
    };
    if word(&["ts", "time", "date", "timestamp"]) || n.ends_with("time") || n.ends_with("date") {
        return false;
    }
    [
        "phone", "msisdn", "mobile", "number", "imei", "imsi", "iccid", "jid",
    ]
    .iter()
    .any(|p| n.contains(p))
        || word(&["tel", "caller", "callee", "sender", "recipient", "contact"])
}

/// Number of the test prefix (`999…`) for a phone number stored as a number: same count of digits
/// (at most 15), random per value and run. Shorter than seven digits: no subscriber number, `None`.
fn to_test_number(secret: &Secret, v: f64) -> Option<f64> {
    if v.fract() != 0.0 || v.abs() < 1e6 {
        return None;
    }
    let digits = format!("{:.0}", v.abs()).len().min(15) as u32;
    let mut rng = Rng::new(secret, &[b"phone number", &v.to_bits().to_le_bytes()]);
    let rest = (0..digits - 3).fold(0u64, |n, _| n * 10 + rng.below(10));
    Some((999 * 10u64.pow(digits - 3) + rest) as f64)
}

impl Ranges {
    /// Value of a number column as it may be shown, and whether a test number replaces it.
    fn shown(&self, path: &str, v: f64) -> (f64, bool) {
        match is_number_name(path)
            .then(|| to_test_number(&self.1, v))
            .flatten()
        {
            Some(t) => (t, true),
            None => (v, false),
        }
    }

    pub fn add(&mut self, path: &str, v: f64, int: bool) {
        let axis = coordinate_axis(path);
        let (v, int, test_number) = match axis {
            Some(a) => (to_test_rect(&self.1, a, v), false, false),
            None => {
                let (v, t) = self.shown(path, v);
                (v, int, t)
            }
        };
        let e = self.0.entry(path.to_string()).or_insert_with(|| RangeStat {
            count: 0,
            min: num_json(v, int),
            max: num_json(v, int),
            example: num_json(v, int),
            moved_to_test_rect: axis,
            test_numbers: false,
        });
        e.count += 1;
        e.test_numbers |= test_number;
        if e.min.as_f64().is_some_and(|m| v < m) {
            e.min = num_json(v, int);
        }
        if e.max.as_f64().is_some_and(|m| v > m) {
            e.max = num_json(v, int);
        }
    }

    /// Unnamed float: if it looks like a coordinate (fractional, magnitude up to 180), it is
    /// replaced like one instead of showing the real value.
    pub fn add_unnamed_float(&mut self, path: &str, v: f64) {
        if v.fract() == 0.0 || v.abs() > 180.0 {
            self.add(path, v, false);
            return;
        }
        let moved = to_test_rect(&self.1, "lon", v);
        let e = self.0.entry(path.to_string()).or_insert_with(|| RangeStat {
            count: 0,
            min: num_json(moved, false),
            max: num_json(moved, false),
            example: num_json(moved, false),
            moved_to_test_rect: Some("lon"),
            test_numbers: false,
        });
        e.count += 1;
        if e.min.as_f64().is_some_and(|m| moved < m) {
            e.min = num_json(moved, false);
        }
        if e.max.as_f64().is_some_and(|m| moved > m) {
            e.max = num_json(moved, false);
        }
    }

    /// Value range from already aggregated values (SQLite: min/max/count over the whole table).
    pub fn set(&mut self, path: &str, count: u64, min: f64, max: f64, example: f64, int: bool) {
        let axis = coordinate_axis(path);
        let mut test_numbers = false;
        // The replacements have no order of the originals: sorted anew.
        let (min, max, example) = match axis {
            Some(a) => {
                let [x, y, z] = [min, max, example].map(|v| to_test_rect(&self.1, a, v));
                (x.min(y).min(z), x.max(y).max(z), z)
            }
            None => {
                let [x, y, z] = [min, max, example].map(|v| {
                    let (v, t) = self.shown(path, v);
                    test_numbers |= t;
                    v
                });
                (x.min(y).min(z), x.max(y).max(z), z)
            }
        };
        let int = int && axis.is_none();
        let f = |v: f64| num_json(v, int);
        self.0.insert(
            path.to_string(),
            RangeStat {
                count,
                min: f(min),
                max: f(max),
                example: f(example),
                moved_to_test_rect: axis,
                test_numbers,
            },
        );
    }
}

/// Text lines (logs) for model and sample: words that occur in many lines (template words
/// like `shutdown`, `SIGTERM`) stay; rare words become `x…` of the same length, every digit
/// becomes `0`. Result: the first `n` lines and the most frequent line shapes with counts.
pub fn text_lines(text: &str, n: usize) -> (Vec<String>, Vec<(usize, String)>) {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let words = |l: &str| -> Vec<String> {
        l.split(|c: char| !c.is_alphabetic() && c != '_')
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut freq: HashMap<String, usize> = HashMap::new();
    for l in &lines {
        let mut ws = words(l);
        ws.sort();
        ws.dedup();
        for w in ws {
            *freq.entry(w).or_default() += 1;
        }
    }
    let min = (lines.len() / 100).max(3);
    let red = |l: &str| -> String {
        let mut out = String::with_capacity(l.len());
        let mut word = String::new();
        let flush = |w: &mut String, out: &mut String| {
            if w.is_empty() {
                return;
            }
            if freq.get(w.as_str()).copied().unwrap_or(0) >= min && w.is_ascii() {
                out.push_str(w);
            } else {
                out.extend(std::iter::repeat_n('x', w.chars().count()));
            }
            w.clear();
        };
        for c in l.chars() {
            if c.is_alphabetic() || c == '_' {
                word.push(c);
                continue;
            }
            flush(&mut word, &mut out);
            out.push(if c.is_numeric() { '0' } else { c });
        }
        flush(&mut word, &mut out);
        // Frequent words are not always template: an email address or a name that appears in
        // many lines (the device's account) would otherwise remain. If the PII gate fires,
        // all words of the line are dropped.
        if scan_text(&out, "").is_empty() {
            out
        } else {
            out.chars()
                .map(|c| if c.is_alphabetic() { 'x' } else { c })
                .collect()
        }
    };
    let first: Vec<String> = lines.iter().take(n).map(|l| red(l)).collect();
    let mut forms: HashMap<String, usize> = HashMap::new();
    for l in &lines {
        *forms.entry(red(l)).or_default() += 1;
    }
    let mut forms: Vec<(usize, String)> = forms.into_iter().map(|(f, c)| (c, f)).collect();
    forms.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    forms.truncate(40);
    (first, forms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protobuf_keeps_field_numbers_and_hides_content() {
        use crate::proto::{Wire, decode, write_field};
        let mut m = Vec::new();
        write_field(6, Wire::Len(b"Anna Muster"), &mut m);
        write_field(8, Wire::I64(47.3769f64.to_bits()), &mut m);
        let mut ranges = Ranges::default();
        let j = Redactor::new().value(&Value::Proto(decode(&m)), "p", &mut ranges);
        assert!(j["6"].is_string() && j["6"] != "Anna Muster", "{j}");
        assert_eq!(j["8"], "<fixed>");
        let r = &ranges.0["p.8"];
        assert_eq!(r.moved_to_test_rect, Some("lon"));
        let text = serde_json::to_string(&ranges).expect("json");
        assert!(!text.contains("47.37"), "{text}");
        assert!(
            !text.contains(&(47.3769f64.to_bits() as i64).to_string()),
            "{text}"
        );
    }

    #[test]
    fn frequent_pii_in_log_lines_is_not_kept() {
        // Same address and same name in every line: frequent, but not a template.
        let log =
            "login hans.meier@mailbox.zz ok\n".repeat(5) + &"session Michael start 12\n".repeat(5);
        let (first, forms) = text_lines(&log, 10);
        let all = format!("{first:?} {forms:?}");
        for leak in ["hans", "meier", "mailbox", "Michael"] {
            assert!(!all.contains(leak), "{leak} in {all}");
        }
        // Template words without PII stay readable.
        let (first, _) = text_lines(&"shutdown SIGTERM 15\n".repeat(5), 1);
        assert_eq!(first, ["shutdown SIGTERM 00"]);
    }

    #[test]
    fn classes() {
        assert_eq!(classify("hans.meier@mailbox.zz"), TextClass::Email);
        assert_eq!(classify("+41 79 123 45 67"), TextClass::Phone);
        assert_eq!(classify("12345"), TextClass::Digits);
        assert_eq!(classify("https://x.org/a"), TextClass::Url);
        assert_eq!(classify("2026-10-20T14:03:12Z"), TextClass::IsoDate);
        assert_eq!(classify("Media/IMG-0001.png"), TextClass::Path);
        assert_eq!(classify("hallo Max, wie gehts?"), TextClass::Free);
        assert_eq!(
            classify("550e8400-e29b-41d4-a716-446655440000"),
            TextClass::Uuid
        );
        assert_eq!(classify(""), TextClass::Empty);
    }

    #[test]
    fn redacts_type_preserving_and_consistent() {
        let mut r = Redactor::new();
        assert_eq!(r.text("hans@mailbox.zz"), "user1@example.org");
        assert_eq!(r.text("eva@mailbox.zz"), "user2@example.org");
        assert_eq!(r.text("HANS@mailbox.zz"), "user1@example.org");
        let p = r.text("+41 79 123 45 67");
        assert!(p.starts_with("+999"), "{p}");
        assert_eq!(p.len(), "+41 79 123 45 67".len());
        assert_eq!(p.chars().filter(|c| *c == ' ').count(), 3);
        let t = r.text("Hallo Max, treffen um 14:03?");
        assert_eq!(
            t.chars().count(),
            "Hallo Max, treffen um 14:03?".chars().count()
        );
        assert_ne!(t, "Hallo Max, treffen um 14:03?");
        assert_eq!(&t[5..6], " ");
        assert_eq!(&t[9..10], ",");
        assert!(t.chars().next().is_some_and(char::is_uppercase));
        // Same input in the same run → same output, also in a second redactor of the run.
        assert_eq!(r.text("Hallo Max, treffen um 14:03?"), t);
        let cyr = r.text("Привет мир");
        assert!(
            cyr.chars()
                .filter(|c| *c != ' ')
                .all(|c| ('\u{0400}'..='\u{04FF}').contains(&c)),
            "{cyr}"
        );
        assert_eq!(cyr.len(), "Привет мир".len());
        let cjk = r.text("你好世界");
        assert!(cjk.chars().all(|c| ('\u{4E00}'..='\u{9FA5}').contains(&c)));
        assert_ne!(cjk, "你好世界");
    }

    #[test]
    fn embedded_pii_is_replaced_and_gate_clean() {
        let mut r = Redactor::new();
        let t = r.text("schreib an hans@mailbox.zz oder +41791234567, Ort 47.3769, 8.5417");
        assert!(t.contains("user1@example.org"), "{t}");
        assert!(scan_text(&t, "").is_empty(), "{t}: {:?}", scan_text(&t, ""));
        assert!(!t.contains("hans") && !t.contains("47.3769"));
    }

    /// Same run: same replacement, in every redactor. Another run: another one, so nobody can
    /// compute replacements of guessed values and compare them.
    #[test]
    fn replacements_depend_on_the_secret_of_the_run() {
        let (a, b) = (Secret::fixed(1), Secret::fixed(2));
        for s in [
            "+41 79 123 45 67",
            "Treffen am Hafen um 14:03",
            "tel:0791234567",
        ] {
            let x = Redactor::with_secret(&a).text(s);
            assert_eq!(x, Redactor::with_secret(&a).text(s));
            assert_ne!(x, Redactor::with_secret(&b).text(s));
            assert_ne!(Redactor::new().text(s), Redactor::new().text(s));
        }
        assert_eq!(format!("{a:?}"), "Secret(…)");
        // Email addresses are numbered over all files of the run.
        let mail = |s: &str| Redactor::with_secret(&a).text(s);
        assert_eq!(mail("eva@quorvin.ch"), "user1@example.org");
        assert_eq!(mail("zeno@quorvin.ch"), "user2@example.org");
        assert_eq!(mail("Eva@quorvin.ch"), "user1@example.org");
        // The secret is not part of any output.
        let ranges = Redactor::with_secret(&a).ranges();
        assert_eq!(serde_json::to_string(&ranges).expect("json"), "{}");
    }

    /// A replaced coordinate keeps neither neighbourhood nor order nor precision, only equality.
    #[test]
    fn coordinates_cannot_be_recalculated() {
        let s = Secret::fixed(1);
        let p = |v: f64| to_test_rect(&s, "lat", v);
        assert_eq!(p(47.3769), p(47.3769));
        assert_eq!(p(0.0), p(-0.0));
        // One step north of each other: the points are spread over the whole rectangle and as
        // often in the wrong order as in the right one.
        let pts: Vec<f64> = (0..400).map(|i| p(47.0 + f64::from(i) * 0.0001)).collect();
        let up = pts.windows(2).filter(|w| w[1] > w[0]).count();
        assert!((140..260).contains(&up), "{up}");
        let far = pts.windows(2).filter(|w| (w[1] - w[0]).abs() > 0.1).count();
        assert!(far > 200, "{far}");
        assert!(pts.iter().all(|x| (0.05..0.95).contains(x)));
        // Six decimals for every original.
        for v in [47.0, 47.4, 47.376_912_345_678] {
            let x = p(v) * 1e6;
            assert!((x - x.round()).abs() < 1e-6, "{x}");
        }
        assert_ne!(p(47.3769), to_test_rect(&Secret::fixed(2), "lat", 47.3769));
        // Column ranges stay a valid range.
        let mut r = Redactor::with_secret(&s).ranges();
        r.set("lat", 3, 46.1, 47.9, 47.3769, false);
        let e = &r.0["lat"];
        let f = |v: &serde_json::Value| v.as_f64().expect("number");
        assert!(f(&e.min) <= f(&e.example) && f(&e.example) <= f(&e.max));
        assert_eq!(f(&e.example), p(47.3769));
        // E7 integers are coordinates as well, not integers in the output.
        r.set(
            "latitude",
            1,
            473_769_000.0,
            473_769_000.0,
            473_769_000.0,
            true,
        );
        assert!(r.0["latitude"].min.is_f64());
    }

    #[test]
    fn phone_numbers_stored_as_numbers_are_replaced() {
        for n in [
            "phone",
            "raw.phoneNumber",
            "msisdn",
            "numbers[*]",
            "tel",
            "jid_row.number",
        ] {
            assert!(is_number_name(n), "{n}");
        }
        for n in [
            "ts",
            "phone_ts",
            "last_mobile_time",
            "count",
            "hotel",
            "duration",
        ] {
            assert!(!is_number_name(n), "{n}");
        }
        let s = Secret::fixed(1);
        let real = [41_790_000_123.0, 41_790_000_456.0, 41_790_000_789.0];
        let mut r = Redactor::with_secret(&s).ranges();
        r.set("phone", 3, real[0], real[2], real[1], true);
        let mut one_by_one = Redactor::with_secret(&s).ranges();
        for v in real {
            one_by_one.add("phone", v, true);
        }
        for e in [&r.0["phone"], &one_by_one.0["phone"]] {
            assert!(e.test_numbers && e.count == 3);
            for v in [&e.min, &e.max, &e.example] {
                let v = v.as_i64().expect("int").to_string();
                assert!(v.starts_with("999") && v.len() == 11, "{v}");
            }
        }
        // Equal numbers stay equal within a run, not between runs.
        assert_eq!(to_test_number(&s, real[0]), to_test_number(&s, real[0]));
        assert_ne!(
            to_test_number(&s, real[0]),
            to_test_number(&Secret::fixed(2), real[0])
        );
        // SIM card number: 19 digits are more than a float holds exactly.
        r.add("iccid", 8_941_000_000_000_000_001.0, true);
        assert_eq!(
            r.0["iccid"].min.as_i64().expect("int").to_string().len(),
            15
        );
        // Short codes, codes and times stay as they are.
        r.add("number", 117.0, true);
        r.add("ts", 1_760_968_992_000.0, true);
        assert_eq!(r.0["number"].example, 117);
        assert_eq!(r.0["ts"].example, 1_760_968_992_000_i64);
        assert!(!r.0["ts"].test_numbers);
    }

    #[test]
    fn numbers_become_ranges_and_blobs_summaries() {
        let mut r = Redactor::new();
        let mut ranges = Ranges::default();
        let v = Value::from_json(
            &serde_json::json!({"ts": 1760968992000_i64, "latitude": 47.37, "longitude": 8.54, "n": "x"}),
        );
        let out = r.value(&v, "", &mut ranges);
        assert_eq!(out["ts"], "<int>");
        assert_eq!(ranges.0["ts"].example, serde_json::json!(1760968992000_i64));
        let lat = ranges.0["latitude"].min.as_f64().expect("f");
        assert!((0.0..=1.0).contains(&lat));
        assert!(flown6_catalog::pii::in_test_rect(
            lat,
            ranges.0["longitude"].min.as_f64().expect("f")
        ));
        let b = blob_summary(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(
            b,
            serde_json::json!({"blob_len": 10, "head_hex": "0102030405060708"})
        );
    }
}
