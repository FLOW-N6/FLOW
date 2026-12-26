//! Synthesizer (safety rule 4) and redacted copy for level-1 verification packages.
//!
//! From a source file in the image a **new** file is created: the schema is carried over (tables,
//! columns, declared types, indexes, triggers, views, `user_version`, encoding, page size), the
//! contents are generated. There is no path that copies bytes of the source file into the output: the
//! source is only read (as a copy in a temp directory, as with every extractor), the output is
//! written exclusively via `CREATE`/`INSERT` or a serializer.
//!
//! Two modes:
//! - [`Mode::Synthesize`] – fixture: row count of the same order of magnitude, texts from a
//!   fantasy generator (PII-gate-safe: `@example.org`, `+999…`, test rectangle), timestamps within the
//!   column's value range and unit (so the format stays derivable), blobs with
//!   preserved magic and generated remainder.
//! - [`Mode::Redact`] – level-1 verification package: all rows, structural quirks preserved (NULLs,
//!   empty strings, text lengths, script, encoding, indexes), texts replaced by the redactor, blobs set to
//!   zero bytes of the same length.
//!
//! Integers below 10^5 outside timestamp columns (IDs, flags, counters, foreign keys)
//! and integer primary keys are preserved so that joins and enumerations stay correct. Equal original values are replaced the same way everywhere
//! (memo); this yields the mapping original → synthetic, with which the ground truth is
//! rewritten in the same step ([`rewrite_truth`]). The mapping never leaves the process, and neither
//! does the random secret of the run the replacements depend on: two runs over the same source
//! give different files.

use crate::inspect::{
    ToolError, columns, file_type, leveldb_entries, open_sqlite, quote_ident, resolve_path,
    sql_string, table_list,
};
use crate::redact::{
    REDACTOR_VERSION, Redactor, Rng, Secret, TextClass, classify, coordinate_axis, fake_phone,
    is_identifier, scramble,
};
use crate::time::{Num, epoch_to_ns, format_iso, ns_to_epoch, parse_iso};
use flown6_catalog::DatetimeFormat;
use flown6_catalog::pii::scan_text;
use flown6_catalog::truth::TruthEntry;
use flown6_image::ImageSource;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Synthesize,
    Redact,
}

#[derive(Debug, Clone)]
pub struct SynthOptions {
    pub mode: Mode,
    /// Upper limit of rows per table in synthesis mode (fixtures stay small).
    pub max_rows: u64,
    /// Secret of the run ([`crate::redact`]); all files of a package share it so that values
    /// occurring in several files are replaced the same way. `default()` starts a new run.
    pub secret: Secret,
}

impl Default for SynthOptions {
    fn default() -> Self {
        SynthOptions {
            mode: Mode::Synthesize,
            max_rows: 10_000,
            secret: Secret::random(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SynthReport {
    pub source_path: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub mode: Mode,
    pub out: String,
    pub source_sha256: String,
    pub out_sha256: String,
    pub redactor_version: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<TableReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truth: Option<TruthReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// PII gate over the generated file (number of hits; details with `flowN6 validate`).
    pub pii_hits: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableReport {
    pub name: String,
    pub source_rows: u64,
    pub rows: u64,
}

/// Result of the ground-truth rewrite – without original values, only field names.
#[derive(Debug, Clone, Serialize)]
pub struct TruthReport {
    pub entries: usize,
    pub rewritten_values: usize,
    /// `truth[i].match.field` / `truth[i].expect.field` whose value was not found in the source.
    pub unmapped: Vec<String>,
}

const TS_FORMATS: [DatetimeFormat; 8] = [
    DatetimeFormat::UnixMs,
    DatetimeFormat::UnixS,
    DatetimeFormat::UnixUs,
    DatetimeFormat::UnixNs,
    DatetimeFormat::AppleCocoaS,
    DatetimeFormat::WebkitUs,
    DatetimeFormat::Filetime,
    DatetimeFormat::AppleCocoaNs,
];
const NS: i128 = 1_000_000_000;
const DAY_NS: i128 = 86_400 * NS;
/// Plausible device times: 2000-01-01 to 2040-01-01.
const PLAUSIBLE: (i128, i128) = (946_684_800 * NS, 2_208_988_800 * NS);

fn num_ns(fmt: DatetimeFormat, v: f64, int: Option<i64>) -> Option<i128> {
    let n = match int {
        Some(i) => Num::Int(i128::from(i)),
        None => Num::Float(v),
    };
    epoch_to_ns(fmt, n).ok()
}

fn plausible(ns: i128) -> bool {
    (PLAUSIBLE.0..PLAUSIBLE.1).contains(&ns)
}

/// Timestamp format of a column from its value range (both ends plausible), otherwise None.
pub fn detect_ts(min: f64, max: f64) -> Option<DatetimeFormat> {
    if min.abs() < 1e7 {
        return None;
    }
    TS_FORMATS.into_iter().find(|f| {
        num_ns(*f, min, None).is_some_and(plausible) && num_ns(*f, max, None).is_some_and(plausible)
    })
}

/// Profile of a column or key: name, time format, value range, uniqueness.
#[derive(Debug, Clone, Default)]
pub struct ColCtx {
    pub name: String,
    pub ts: Option<DatetimeFormat>,
    pub range: Option<(f64, f64)>,
    pub unique: bool,
    pub pk: bool,
}

impl ColCtx {
    pub fn named(name: &str) -> ColCtx {
        ColCtx {
            name: name.to_string(),
            ..ColCtx::default()
        }
    }
}

/// Memoized mapping original → generated. Lives only in memory.
pub struct Mapper {
    pub mode: Mode,
    secret: Secret,
    red: Redactor,
    text: HashMap<String, String>,
    used_text: HashSet<String>,
    ints: HashMap<i64, i64>,
    used_ints: HashMap<String, HashSet<i64>>,
    floats: HashMap<u64, f64>,
    /// (original ns, generated ns) of all time values, for the ground truth.
    times: Vec<(i128, i128)>,
}

const CONS: &[char] = &[
    'b', 'd', 'f', 'g', 'k', 'l', 'm', 'n', 'p', 'r', 's', 't', 'v', 'z', 'q', 'x',
];
const VOWELS: &[char] = &['a', 'e', 'i', 'o', 'u'];

/// Fantasy text of the same shape: letter runs become syllable words of the same length
/// (capitalization is kept), digits become digits, everything else stays.
fn fantasy(s: &str, rng: &mut Rng) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pos_in_word = 0usize;
    for c in s.chars() {
        if c.is_ascii_alphabetic() {
            let mut n = if pos_in_word.is_multiple_of(2) {
                rng.pick(CONS)
            } else {
                rng.pick(VOWELS)
            };
            if c.is_ascii_uppercase() {
                n = n.to_ascii_uppercase();
            }
            out.push(n);
            pos_in_word += 1;
        } else {
            pos_in_word = 0;
            out.push(if c.is_ascii_digit() {
                char::from(b'0' + rng.below(10) as u8)
            } else {
                c
            });
        }
    }
    out
}

/// Integers below this limit (at most 5 digits: counters, flags, small IDs) stay;
/// longer ones may be phone numbers, account or device IDs and are replaced.
const KEEP_INT_BELOW: u64 = 100_000;

fn random_digits(len: usize, rng: &mut Rng, nonzero_first: bool) -> String {
    (0..len)
        .map(|i| {
            if i == 0 && nonzero_first {
                char::from(b'1' + rng.below(9) as u8)
            } else {
                char::from(b'0' + rng.below(10) as u8)
            }
        })
        .collect()
}

fn random_hex_like(s: &str, rng: &mut Rng) -> String {
    const H: &[char] = &[
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
    ];
    s.chars()
        .map(|c| {
            if c.is_ascii_hexdigit() {
                let h = rng.pick(H);
                if c.is_ascii_uppercase() {
                    h.to_ascii_uppercase()
                } else {
                    h
                }
            } else {
                c
            }
        })
        .collect()
}

fn trailing_zeros(v: i64) -> u32 {
    if v == 0 {
        return 0;
    }
    let mut z = 0;
    let mut x = v;
    while x % 10 == 0 && z < 9 {
        x /= 10;
        z += 1;
    }
    z
}

impl Mapper {
    pub fn new(mode: Mode, secret: &Secret) -> Mapper {
        Mapper {
            mode,
            secret: secret.clone(),
            red: Redactor::with_secret(secret),
            text: HashMap::new(),
            used_text: HashSet::new(),
            ints: HashMap::new(),
            used_ints: HashMap::new(),
            floats: HashMap::new(),
            times: Vec::new(),
        }
    }

    /// New time in the same unit: within the column's value range, otherwise shifted by ±180 days.
    fn new_time(&self, ns: i128, range_ns: Option<(i128, i128)>, rng: &mut Rng) -> i128 {
        match range_ns {
            Some((lo, hi)) if hi > lo => lo + (rng.unit() * (hi - lo) as f64) as i128,
            _ => ns + ((rng.unit() * 2.0 - 1.0) * 180.0 * DAY_NS as f64) as i128,
        }
    }

    pub fn int(&mut self, v: i64, ctx: &ColCtx) -> i64 {
        let ts = ctx.ts.or_else(|| detect_ts(v as f64, v as f64));
        let large = v.unsigned_abs() >= KEEP_INT_BELOW;
        if ts.is_none() && (!large || ctx.pk) {
            return v;
        }
        if let Some(x) = self.ints.get(&v) {
            return *x;
        }
        let mut out = v;
        for attempt in 0..32u8 {
            let mut rng = Rng::new(
                &self.secret,
                &[b"int", &v.to_le_bytes(), ctx.name.as_bytes(), &[attempt]],
            );
            out = match ts {
                Some(fmt) => {
                    let Some(ns) = num_ns(fmt, v as f64, Some(v)) else {
                        return v;
                    };
                    let range_ns = ctx.range.and_then(|(lo, hi)| {
                        Some((
                            num_ns(fmt, lo, Some(lo as i64))?,
                            num_ns(fmt, hi, Some(hi as i64))?,
                        ))
                    });
                    let new_ns = self.new_time(ns, range_ns, &mut rng);
                    let raw = match ns_to_epoch(fmt, new_ns) {
                        Num::Int(i) => i64::try_from(i).unwrap_or(v),
                        Num::Float(f) => f as i64,
                    };
                    let unit = 10i64.pow(trailing_zeros(v));
                    let r = raw - raw.rem_euclid(unit);
                    if let Some(final_ns) = num_ns(fmt, r as f64, Some(r)) {
                        self.times.push((ns, final_ns));
                    }
                    r
                }
                None => {
                    let digits = v.unsigned_abs().to_string().len();
                    let s: i64 = random_digits(digits, &mut rng, true).parse().unwrap_or(v);
                    if v < 0 { -s } else { s }
                }
            };
            let used = self.used_ints.entry(ctx.name.clone()).or_default();
            if !ctx.unique || used.insert(out) {
                break;
            }
        }
        self.ints.insert(v, out);
        out
    }

    pub fn float(&mut self, v: f64, ctx: &ColCtx) -> f64 {
        if let Some(x) = self.floats.get(&v.to_bits()) {
            return *x;
        }
        let mut rng = Rng::new(
            &self.secret,
            &[b"float", &v.to_bits().to_le_bytes(), ctx.name.as_bytes()],
        );
        let ts = ctx.ts.or_else(|| detect_ts(v, v));
        let out = if coordinate_axis(&ctx.name).is_some() {
            0.05 + 0.9 * rng.unit()
        } else if let Some(fmt) = ts {
            let Some(ns) = num_ns(fmt, v, None) else {
                return v;
            };
            let range_ns = ctx
                .range
                .and_then(|(lo, hi)| Some((num_ns(fmt, lo, None)?, num_ns(fmt, hi, None)?)));
            let new_ns = self.new_time(ns, range_ns, &mut rng);
            let r = match ns_to_epoch(fmt, new_ns) {
                Num::Int(i) => i as f64,
                Num::Float(f) => (f * 1000.0).round() / 1000.0,
            };
            if let Some(final_ns) = num_ns(fmt, r, None) {
                self.times.push((ns, final_ns));
            }
            r
        } else {
            match ctx.range {
                Some((lo, hi)) if hi > lo => lo + rng.unit() * (hi - lo),
                // Without a value range (tree formats, column with only one value) the real value would
                // remain – including a coordinate under a name like `x` or in a list.
                // Small integers (flags, counters) stay, as with integers.
                _ if v.is_finite() && v.fract() != 0.0 => v * (0.5 + rng.unit()),
                _ if v.is_finite() && v.abs() >= KEEP_INT_BELOW as f64 => {
                    (v * (0.5 + rng.unit())).round()
                }
                _ => v,
            }
        };
        self.floats.insert(v.to_bits(), out);
        out
    }

    pub fn text(&mut self, s: &str, ctx: &ColCtx) -> String {
        if let Some(x) = self.text.get(s) {
            return x.clone();
        }
        let mut out = s.to_string();
        for attempt in 0..16u8 {
            out = self.gen_text(s, ctx, attempt);
            let clash =
                out != s && self.used_text.contains(&out) && classify(s) != TextClass::Email;
            if !clash && (out.is_empty() || scan_text(&out, "").is_empty()) {
                break;
            }
            if attempt == 15 {
                out = s
                    .chars()
                    .map(|c| if c.is_alphanumeric() { 'x' } else { c })
                    .collect();
            }
        }
        self.used_text.insert(out.clone());
        self.text.insert(s.to_string(), out.clone());
        out
    }

    fn gen_text(&mut self, s: &str, ctx: &ColCtx, attempt: u8) -> String {
        let mut rng = Rng::new(&self.secret, &[b"text", s.as_bytes(), &[attempt]]);
        let class = classify(s);
        if class == TextClass::Empty {
            return String::new();
        }
        // Number as text: small values stay (IDs, flags), timestamps and large numbers as with integers.
        if class == TextClass::Digits {
            if s.len() < 5 {
                return s.to_string();
            }
            if let Ok(v) = s.parse::<i64>() {
                let r = self.int(v, ctx);
                if r != v && r.to_string().len() == s.len() {
                    return r.to_string();
                }
            }
            return random_digits(s.len(), &mut rng, !s.starts_with('0'));
        }
        if self.mode == Mode::Redact {
            if class == TextClass::IsoDate
                && let Some(t) = self.iso(s, &mut rng)
            {
                return t;
            }
            return if attempt == 0 {
                self.red.text(s)
            } else {
                scramble(s, &mut rng)
            };
        }
        match class {
            TextClass::Email => self.red.email(s),
            TextClass::Phone => fake_phone(s, &mut rng),
            TextClass::Url => format!("https://example.org/{}", fantasy("abcdefg", &mut rng)),
            TextClass::Uuid | TextClass::Hex => random_hex_like(s, &mut rng),
            TextClass::IsoDate => self
                .iso(s, &mut rng)
                .unwrap_or_else(|| scramble(s, &mut rng)),
            TextClass::Path => match s.rsplit_once('.') {
                Some((stem, ext)) if (1..=5).contains(&ext.len()) => {
                    format!("{}.{ext}", scramble(stem, &mut rng))
                }
                _ => scramble(s, &mut rng),
            },
            _ => {
                // `fantasy` only knows ASCII; everything else (including digits of other scripts such as
                // `０７９…` or `٠٧٩…`) is replaced by `scramble`.
                if s.chars()
                    .any(|c| !c.is_ascii() && (c.is_alphabetic() || c.is_numeric()))
                {
                    scramble(s, &mut rng)
                } else {
                    fantasy(s, &mut rng)
                }
            }
        }
    }

    /// ISO time in text: shifted, in the same form (separators, fractions, zone).
    fn iso(&mut self, s: &str, rng: &mut Rng) -> Option<String> {
        // `parse_iso` skips surrounding whitespace; the fixed positions below apply to the core.
        let lead = &s[..s.len() - s.trim_start().len()];
        let trail = &s[s.trim_end().len()..];
        let s = s.trim();
        if !s.is_char_boundary(10) || !s.is_char_boundary(11) || !s.is_char_boundary(19) {
            return None;
        }
        let (ns, off) = parse_iso(s).ok()?;
        let utc = ns - i128::from(off.unwrap_or(0)) * NS;
        let new_utc = self.new_time(utc, None, rng);
        let new_utc = new_utc - new_utc.rem_euclid(NS);
        let local = new_utc + i128::from(off.unwrap_or(0)) * NS;
        let f = format_iso(local);
        if s.len() < 19 || f.len() < 19 {
            return None;
        }
        let mut out = String::new();
        out.push_str(&f[..10]);
        out.push_str(&s[10..11]);
        out.push_str(&f[11..19]);
        let rest = &s[19..];
        let zone = if let Some(fr) = rest.strip_prefix('.') {
            let digits = fr.chars().take_while(char::is_ascii_digit).count();
            out.push('.');
            out.push_str(&"0".repeat(digits));
            &fr[digits..]
        } else {
            rest
        };
        out.push_str(zone);
        let (check, _) = parse_iso(&out).ok()?;
        self.times
            .push((utc, check - i128::from(off.unwrap_or(0)) * NS));
        Some(format!("{lead}{out}{trail}"))
    }

    pub fn blob(&mut self, b: &[u8]) -> Vec<u8> {
        if self.mode == Mode::Redact {
            return vec![0u8; b.len()];
        }
        let len = b.len().min(1 << 20);
        let magic = if flown6_case::thumb::sniff_mime(b).is_some()
            || b.starts_with(b"bplist")
            || b.starts_with(b"SQLite")
        {
            8.min(len)
        } else {
            0
        };
        let mut rng = Rng::new(
            &self.secret,
            &[
                b"blob",
                &(b.len() as u64).to_le_bytes(),
                &b[..b.len().min(64)],
            ],
        );
        let mut out = b[..magic].to_vec();
        out.extend((magic..len).map(|_| rng.byte()));
        out
    }

    pub fn value(
        &mut self,
        v: rusqlite::types::ValueRef<'_>,
        ctx: &ColCtx,
    ) -> rusqlite::types::Value {
        use rusqlite::types::{Value as V, ValueRef as R};
        match v {
            R::Null => V::Null,
            R::Integer(i) => V::Integer(self.int(i, ctx)),
            R::Real(f) => V::Real(self.float(f, ctx)),
            R::Text(t) => V::Text(self.text(&String::from_utf8_lossy(t), ctx)),
            R::Blob(b) => V::Blob(self.blob(b)),
        }
    }
}

/// Values from the ground truth that make a source row "important" (it must go into the fixture).
#[derive(Default)]
struct Needles {
    texts: HashSet<String>,
    nums: Vec<f64>,
    times: Vec<(i128, i128)>,
}

impl Needles {
    fn from_truth(entries: &[TruthEntry]) -> Needles {
        let mut n = Needles::default();
        for e in entries {
            let tol = i128::from(e.tolerance_s.unwrap_or(0));
            for v in e.matcher.values().chain(e.expect.values()) {
                match v {
                    serde_json::Value::String(s) => {
                        n.texts.insert(s.clone());
                        if let Ok((ns, off)) = parse_iso(s) {
                            n.times.push((
                                (ns - i128::from(off.unwrap_or(0)) * NS).div_euclid(NS),
                                tol,
                            ));
                        }
                    }
                    serde_json::Value::Number(x) => n.nums.extend(x.as_f64()),
                    _ => {}
                }
            }
        }
        n
    }

    fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.nums.is_empty()
    }

    fn hit(&self, v: rusqlite::types::ValueRef<'_>, ctx: &ColCtx) -> bool {
        use rusqlite::types::ValueRef as R;
        let num = |f: f64, int: Option<i64>| {
            self.nums.contains(&f)
                || self.texts.contains(&match int {
                    Some(i) => i.to_string(),
                    None => f.to_string(),
                })
                || ctx
                    .ts
                    .and_then(|fmt| num_ns(fmt, f, int))
                    .is_some_and(|ns| {
                        self.times
                            .iter()
                            .any(|(s, tol)| (ns.div_euclid(NS) - s).abs() <= *tol)
                    })
        };
        match v {
            R::Integer(i) => num(i as f64, Some(i)),
            R::Real(f) => num(f, None),
            R::Text(t) => self.texts.contains(String::from_utf8_lossy(t).as_ref()),
            _ => false,
        }
    }
}

/// Row count of the fixture: up to 100 the same, above that the same order of magnitude (10^k), capped.
pub fn target_rows(n: u64, opts: &SynthOptions) -> u64 {
    if opts.mode == Mode::Redact || n <= 100 {
        return n;
    }
    let mut p = 1u64;
    while p.saturating_mul(10) <= n {
        p *= 10;
    }
    p.min(opts.max_rows.max(1))
}

/// Generates a file from `path` in the image to `out`; with `truth` the ground truth is rewritten
/// to the generated values in the same step (returns: rewritten entries).
pub fn synthesize_file(
    image: &dyn ImageSource,
    path: &str,
    out: &Path,
    truth: Option<&[TruthEntry]>,
    opts: &SynthOptions,
) -> Result<(SynthReport, Option<Vec<TruthEntry>>), ToolError> {
    let path = resolve_path(image, path)?;
    let ty = file_type(image, &path);
    let source_sha256 = if ty == "leveldb" {
        leveldb_dir_hash(image, &path)?
    } else {
        image.hash(&path)?.sha256
    };
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut mapper = Mapper::new(opts.mode, &opts.secret);
    let needles = truth.map(Needles::from_truth).unwrap_or_default();
    let mut warnings = Vec::new();
    let mut tables = Vec::new();
    match ty {
        "sqlite" => {
            let (_dir, src) = open_sqlite(image, &path)?;
            tables = synth_sqlite(&src, out, &mut mapper, &needles, opts, &mut warnings)?;
        }
        "json" | "plist" | "xml" => {
            let size = image.entry(&path).map_or(0, |e| e.size);
            let mut f = image.open(&path)?;
            let data = crate::extract::read_all(&mut *f, "tree", size)?;
            let bytes = match ty {
                "json" => synth_json(&data, &mut mapper)?,
                "plist" => synth_plist(&data, &mut mapper)?,
                _ => synth_xml(&data, &mut mapper)?,
            };
            write_new(out, &bytes)?;
        }
        "segb" => {
            let size = image.entry(&path).map_or(0, |e| e.size);
            let mut f = image.open(&path)?;
            let data = crate::extract::read_all(&mut *f, "segb", size)?;
            write_new(out, &synth_segb(&data, &mut mapper)?)?;
        }
        "leveldb" => synth_leveldb(image, &path, out, &mut mapper, &mut warnings)?,
        other => return Err(ToolError::Unsupported(other.to_string())),
    }
    let out_sha256 = if out.is_dir() {
        dir_hash(out)?
    } else {
        flown6_catalog::sha256_hex(&std::fs::read(out)?)
    };
    if out_sha256 == source_sha256 {
        // Must never happen; if it does, the output is removed instead of leaving a copy behind.
        let _ = if out.is_dir() {
            std::fs::remove_dir_all(out)
        } else {
            std::fs::remove_file(out)
        };
        return Err(ToolError::Other(
            "Output is identical to the source file – aborted".into(),
        ));
    }
    let pii_hits = if out.is_dir() {
        walk(out)
            .iter()
            .map(|p| crate::pii_scan::pii_scan_file(p, "").len())
            .sum()
    } else {
        crate::pii_scan::pii_scan_file(out, "").len()
    };
    let (rewritten, truth_report) = match truth {
        Some(entries) => {
            let (e, r) = rewrite_truth(entries, &mapper);
            (Some(e), Some(r))
        }
        None => (None, None),
    };
    let report = SynthReport {
        source_path: path,
        ty: ty.to_string(),
        mode: opts.mode,
        out: out.display().to_string(),
        source_sha256,
        out_sha256,
        redactor_version: REDACTOR_VERSION,
        tables,
        truth: truth_report,
        warnings,
        pii_hits,
    };
    Ok((report, rewritten))
}

fn write_new(out: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    if out.is_dir() {
        return Err(ToolError::Other(format!(
            "{} is a directory",
            out.display()
        )));
    }
    std::fs::write(out, bytes)?;
    Ok(())
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut items: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        items.sort();
        for p in items {
            if p.is_dir() {
                v.extend(walk(&p));
            } else {
                v.push(p);
            }
        }
    }
    v
}

fn dir_hash(dir: &Path) -> Result<String, ToolError> {
    let mut s = String::new();
    for p in walk(dir) {
        s.push_str(&flown6_catalog::sha256_hex(&std::fs::read(&p)?));
        s.push('\n');
    }
    Ok(flown6_catalog::sha256_hex(s.as_bytes()))
}

fn leveldb_dir_hash(image: &dyn ImageSource, path: &str) -> Result<String, ToolError> {
    let dir = crate::extract::leveldb::parent_dir(path);
    let prefix = format!("{dir}/");
    let mut s = String::new();
    for e in image.entries().iter().filter(|e| {
        e.path
            .strip_prefix(&prefix)
            .is_some_and(|n| !n.contains('/'))
    }) {
        s.push_str(&image.hash(&e.path)?.sha256);
        s.push('\n');
    }
    Ok(flown6_catalog::sha256_hex(s.as_bytes()))
}

fn pragma_text(c: &rusqlite::Connection, p: &str) -> String {
    c.query_row(&format!("PRAGMA {p}"), [], |r| {
        r.get::<_, rusqlite::types::Value>(0)
    })
    .map(|v| match v {
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Text(t) => t,
        _ => String::new(),
    })
    .unwrap_or_default()
}

/// Columns with a unique value (primary key or single-column UNIQUE index).
fn unique_columns(src: &rusqlite::Connection, table: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let sql = format!(
        "SELECT ii.name FROM pragma_index_list({t}) il, pragma_index_info(il.name) ii WHERE il.\"unique\" = 1 AND (SELECT count(*) FROM pragma_index_info(il.name)) = 1",
        t = sql_string(table)
    );
    if let Ok(mut st) = src.prepare(&sql)
        && let Ok(rows) = st.query_map([], |r| r.get::<_, Option<String>>(0))
    {
        out.extend(rows.flatten().flatten());
    }
    out
}

/// Executes an `sql` entry from the source's `sqlite_master` on the new database: exactly
/// one statement, and only `CREATE`. Depending on the SQLite version, only the first statement
/// of the entry is checked on open; whatever a crafted file appends after it
/// (`…; VACUUM INTO '/path'`) must not run here (`execute` rejects it, unlike
/// `execute_batch`).
fn create_from_schema(dst: &rusqlite::Connection, sql: &str) -> Result<(), ToolError> {
    let head = sql.trim_start().get(..7).unwrap_or("");
    if !head.eq_ignore_ascii_case("create ") {
        return Err(ToolError::Other("not a CREATE".into()));
    }
    dst.execute(sql, [])?;
    Ok(())
}

fn synth_sqlite(
    src: &rusqlite::Connection,
    out: &Path,
    m: &mut Mapper,
    needles: &Needles,
    opts: &SynthOptions,
    warnings: &mut Vec<String>,
) -> Result<Vec<TableReport>, ToolError> {
    if out.exists() {
        std::fs::remove_file(out)?;
    }
    let dst = rusqlite::Connection::open(out)?;
    // Encoding and page size must be set before the first table. No foreign-key checks: the rows
    // are copied table by table in the order of the schema, children before their parents, and
    // rewritten values – the copy of an app database with `REFERENCES` failed on the first such row.
    // The setting belongs to the connection, not to the file.
    let enc = pragma_text(src, "encoding");
    dst.execute_batch(&format!(
        "PRAGMA foreign_keys = OFF; PRAGMA encoding = {}; PRAGMA page_size = {}; PRAGMA auto_vacuum = {};",
        sql_string(if enc.is_empty() { "UTF-8" } else { &enc }),
        pragma_text(src, "page_size").parse::<i64>().unwrap_or(4096),
        pragma_text(src, "auto_vacuum").parse::<i64>().unwrap_or(0)
    ))?;
    let list = table_list(src)?;
    let master: Vec<(String, String, Option<String>)> = {
        let mut st = src.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY rowid")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?
    };
    let mut created = HashSet::new();
    for (ty, name, sql) in &master {
        let Some(sql) = sql else { continue };
        if ty != "table"
            || name.starts_with("sqlite_")
            || list.iter().any(|(n, k, _)| n == name && k == "shadow")
        {
            continue;
        }
        match create_from_schema(&dst, sql) {
            Ok(()) => {
                created.insert(name.clone());
            }
            Err(e) => warnings.push(format!("Table `{name}` not created: {e}")),
        }
    }
    let mut reports = Vec::new();
    dst.execute_batch("BEGIN")?;
    for (name, kind, without_rowid) in &list {
        if !created.contains(name) || kind == "shadow" {
            continue;
        }
        let cols: Vec<_> = columns(src, name)?
            .into_iter()
            .filter(|c| c.hidden == 0)
            .collect();
        if cols.is_empty() {
            continue;
        }
        let uniq = unique_columns(src, name);
        let t = quote_ident(name);
        let mut ctxs = Vec::new();
        for c in &cols {
            let q = quote_ident(&c.name);
            let range = src
                .query_row(
                    &format!(
                        "SELECT min({q}), max({q}) FROM {t} WHERE typeof({q}) IN ('integer','real')"
                    ),
                    [],
                    |r| Ok((r.get::<_, Option<f64>>(0)?, r.get::<_, Option<f64>>(1)?)),
                )
                .ok()
                .and_then(|(a, b)| Some((a?, b?)));
            let pk = c.pk > 0 && (c.decl_type.eq_ignore_ascii_case("INTEGER") || *without_rowid);
            ctxs.push(ColCtx {
                name: c.name.clone(),
                ts: range.and_then(|(a, b)| detect_ts(a, b)),
                range,
                unique: c.pk > 0 || uniq.contains(&c.name),
                pk,
            });
        }
        let source_rows = src
            .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0) as u64;
        let target = target_rows(source_rows, opts);
        let col_list: Vec<String> = cols.iter().map(|c| quote_ident(&c.name)).collect();
        let rowid = !without_rowid;
        let select = format!(
            "SELECT {}{} FROM {t}{}",
            if rowid { "rowid, " } else { "" },
            col_list.join(", "),
            if rowid { " ORDER BY rowid" } else { "" }
        );
        let insert = format!(
            "INSERT INTO {t}({}{}) VALUES ({})",
            if rowid { "rowid, " } else { "" },
            col_list.join(", "),
            vec!["?"; cols.len() + usize::from(rowid)].join(", ")
        );
        let mut ins = dst.prepare(&insert)?;
        let mut st = src.prepare(&select)?;
        let mut rows = st.query([])?;
        let mut idx = 0u64;
        let mut written = 0u64;
        let off = usize::from(rowid);
        while let Some(r) = rows.next()? {
            let take = idx < target
                || (0..cols.len())
                    .any(|i| r.get_ref(i + off).is_ok_and(|v| needles.hit(v, &ctxs[i])));
            idx += 1;
            if !take {
                if idx >= target && needles.is_empty() {
                    break;
                }
                continue;
            }
            let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(cols.len() + off);
            if rowid {
                vals.push(rusqlite::types::Value::Integer(r.get::<_, i64>(0)?));
            }
            for (i, ctx) in ctxs.iter().enumerate() {
                vals.push(m.value(r.get_ref(i + off)?, ctx));
            }
            ins.execute(rusqlite::params_from_iter(vals.iter()))?;
            written += 1;
        }
        reports.push(TableReport {
            name: name.clone(),
            source_rows,
            rows: written,
        });
    }
    dst.execute_batch("COMMIT")?;
    for (ty, name, sql) in &master {
        let Some(sql) = sql else { continue };
        if ty == "table" || name.starts_with("sqlite_") {
            continue;
        }
        if let Err(e) = create_from_schema(&dst, sql) {
            warnings.push(format!("{ty} `{name}` not created: {e}"));
        }
    }
    dst.execute_batch(&format!(
        "PRAGMA user_version = {}; PRAGMA application_id = {}; VACUUM;",
        pragma_text(src, "user_version").parse::<i64>().unwrap_or(0),
        pragma_text(src, "application_id")
            .parse::<i64>()
            .unwrap_or(0)
    ))?;
    Ok(reports)
}

fn json_value(v: &serde_json::Value, key: &str, m: &mut Mapper) -> serde_json::Value {
    use serde_json::Value as J;
    let ctx = ColCtx::named(key);
    match v {
        J::String(s) => J::String(m.text(s, &ctx)),
        J::Number(n) => match n.as_i64() {
            Some(i) => J::from(m.int(i, &ctx)),
            None => n
                .as_f64()
                .and_then(|f| serde_json::Number::from_f64(m.float(f, &ctx)))
                .map_or(J::Null, J::Number),
        },
        J::Array(a) => J::Array(a.iter().map(|x| json_value(x, key, m)).collect()),
        J::Object(o) => J::Object(
            o.iter()
                .map(|(k, x)| {
                    (
                        if is_identifier(k) {
                            k.clone()
                        } else {
                            m.text(k, &ColCtx::named("key"))
                        },
                        json_value(x, k, m),
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn synth_json(data: &[u8], m: &mut Mapper) -> Result<Vec<u8>, ToolError> {
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let v: serde_json::Value =
        serde_json::from_slice(data).map_err(|e| ToolError::Other(format!("json: {e}")))?;
    let out = json_value(&v, "", m);
    let pretty = data.contains(&b'\n');
    let res = if pretty {
        serde_json::to_vec_pretty(&out)
    } else {
        serde_json::to_vec(&out)
    };
    res.map_err(|e| ToolError::Other(e.to_string()))
}

/// Structure keys of NSKeyedArchiver archives stay unchanged.
const PLIST_STRUCTURE_KEYS: &[&str] = &["$classname", "$classes", "$archiver", "$version", "$top"];

fn plist_value(v: &plist::Value, key: &str, m: &mut Mapper) -> plist::Value {
    use plist::Value as P;
    let ctx = ColCtx::named(key);
    match v {
        P::String(s)
            if PLIST_STRUCTURE_KEYS.contains(&key)
                || (s.starts_with("NS") && is_identifier(s))
                || s == "$null" =>
        {
            P::String(s.clone())
        }
        P::String(s) => P::String(m.text(s, &ctx)),
        P::Integer(i) => match i.as_signed() {
            Some(x) => P::Integer(m.int(x, &ctx).into()),
            None => P::Integer(*i),
        },
        P::Real(f) => P::Real(m.float(*f, &ctx)),
        P::Data(d) => P::Data(m.blob(d)),
        P::Date(d) => {
            let st: std::time::SystemTime = (*d).into();
            let ns = match st.duration_since(std::time::UNIX_EPOCH) {
                Ok(x) => x.as_nanos() as i128,
                Err(e) => -(e.duration().as_nanos() as i128),
            };
            let s = (ns.div_euclid(NS)) as f64;
            let new_s = m.float(
                s,
                &ColCtx {
                    ts: Some(DatetimeFormat::UnixS),
                    ..ctx
                },
            );
            let t = if new_s >= 0.0 {
                std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(new_s)
            } else {
                std::time::UNIX_EPOCH
            };
            P::Date(t.into())
        }
        P::Array(a) => P::Array(a.iter().map(|x| plist_value(x, key, m)).collect()),
        P::Dictionary(d) => {
            let mut nd = plist::Dictionary::new();
            for (k, x) in d {
                let nk = if is_identifier(k) || PLIST_STRUCTURE_KEYS.contains(&k.as_str()) {
                    k.clone()
                } else {
                    m.text(k, &ColCtx::named("key"))
                };
                nd.insert(nk, plist_value(x, k, m));
            }
            P::Dictionary(nd)
        }
        other => other.clone(),
    }
}

fn synth_plist(data: &[u8], m: &mut Mapper) -> Result<Vec<u8>, ToolError> {
    let v = plist::Value::from_reader(std::io::Cursor::new(data))
        .map_err(|e| ToolError::Other(format!("plist: {e}")))?;
    let out = plist_value(&v, "", m);
    let mut buf = Vec::new();
    let res = if data.starts_with(b"bplist") {
        out.to_writer_binary(&mut buf)
    } else {
        out.to_writer_xml(&mut buf)
    };
    res.map_err(|e| ToolError::Other(format!("plist: {e}")))?;
    Ok(buf)
}

/// Number range in which an 8- or 4-byte value without schema counts as a floating-point number.
fn float_like(x: f64) -> bool {
    x == 0.0 || (x.is_finite() && (1e-6..1e15).contains(&x.abs()))
}

/// New floating-point number without column name: times via the mapper, everything else (including coordinates,
/// which are not recognizable without names) is replaced within the order of magnitude.
fn proto_float(x: f64, name: &str, m: &mut Mapper) -> f64 {
    let (lo, hi) = (x * 0.5, x * 1.5);
    let ctx = ColCtx {
        range: (lo != hi).then(|| (lo.min(hi), lo.max(hi))),
        ..ColCtx::named(name)
    };
    m.float(x, &ctx)
}

/// Structure stays (field numbers, order, wire types), contents are replaced.
fn synth_proto(data: &[u8], depth: usize, m: &mut Mapper) -> Vec<u8> {
    use crate::proto::{Wire, parse_fields, printable, write_field};
    if let Some(s) = printable(data) {
        return m.text(s, &ColCtx::named("payload")).into_bytes();
    }
    let fields = if depth < 32 { parse_fields(data) } else { None };
    let Some(fields) = fields else {
        return m.blob(data);
    };
    let mut out = Vec::new();
    for (number, wire) in fields {
        let name = number.to_string();
        match wire {
            Wire::Varint(v) => {
                let new = m.int(v as i64, &ColCtx::named(&name)) as u64;
                write_field(number, Wire::Varint(new), &mut out);
            }
            Wire::I64(v) if float_like(f64::from_bits(v)) => {
                let new = proto_float(f64::from_bits(v), &name, m);
                write_field(number, Wire::I64(new.to_bits()), &mut out);
            }
            Wire::I64(v) => {
                let new = m.int(v as i64, &ColCtx::named(&name)) as u64;
                write_field(number, Wire::I64(new), &mut out);
            }
            Wire::I32(v) if float_like(f64::from(f32::from_bits(v))) => {
                let new = proto_float(f64::from(f32::from_bits(v)), &name, m) as f32;
                write_field(number, Wire::I32(new.to_bits()), &mut out);
            }
            Wire::I32(v) => {
                let new = m.int(i64::from(v as i32), &ColCtx::named(&name)) as i32 as u32;
                write_field(number, Wire::I32(new), &mut out);
            }
            Wire::Len(b) => {
                let new = synth_proto(b, depth + 1, m);
                write_field(number, Wire::Len(&new), &mut out);
            }
        }
    }
    out
}

fn synth_segb(data: &[u8], m: &mut Mapper) -> Result<Vec<u8>, ToolError> {
    use crate::extract::segb;
    let mut file = segb::parse(data)?;
    let time = ColCtx {
        ts: Some(DatetimeFormat::AppleCocoaS),
        ..ColCtx::named("created")
    };
    if let Some(t) = &mut file.created {
        *t = m.float(*t, &time);
    }
    for r in &mut file.records {
        r.created = m.float(r.created, &time);
        r.timestamp2 = r.timestamp2.map(|t| m.float(t, &time));
        r.payload = synth_proto(&r.payload, 0, m);
    }
    Ok(segb::write(&file))
}

/// Attributes whose values are structure (Android `shared_prefs`: `name`) stay unchanged.
const XML_STRUCTURE_ATTRS: &[&str] = &[
    "name",
    "type",
    "version",
    "encoding",
    "standalone",
    "id",
    "class",
];

fn synth_xml(data: &[u8], m: &mut Mapper) -> Result<Vec<u8>, ToolError> {
    use quick_xml::events::{BytesCData, BytesStart, BytesText, Event};
    if data.starts_with(b"ABX\0") {
        return Err(ToolError::Unsupported("Android Binary XML (ABX)".into()));
    }
    let err = |e: String| ToolError::Other(format!("xml: {e}"));
    let mut reader = quick_xml::Reader::from_reader(data);
    let mut writer = quick_xml::Writer::new(Vec::new());
    let mut buf = Vec::new();
    let mut current = String::new();
    loop {
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| err(e.to_string()))?;
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let name = e.name().as_ref().to_string();
                let mut ne = BytesStart::new(name.clone());
                for a in e.attributes().flatten() {
                    let k = a.key.as_ref().to_string();
                    let v = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_default();
                    // Structure attributes only stay if their value is an identifier (as with
                    // keys): `name="Hans Huber"` or `id="41791234567"` are content.
                    let nv = if (XML_STRUCTURE_ATTRS.contains(&k.as_str()) && is_identifier(&v))
                        || k.starts_with("xmlns")
                    {
                        v
                    } else {
                        m.text(&v, &ColCtx::named(&k))
                    };
                    ne.push_attribute((k.as_str(), nv.as_str()));
                }
                current = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == "name")
                    .map(|a| a.value.as_ref().to_string())
                    .unwrap_or(name);
                let out = if matches!(ev, Event::Empty(_)) {
                    Event::Empty(ne)
                } else {
                    Event::Start(ne)
                };
                writer.write_event(out).map_err(|e| err(e.to_string()))?;
            }
            Event::Text(t) => {
                let s = t.xml10_content().into_owned();
                let ns = if s.trim().is_empty() {
                    s
                } else {
                    m.text(&s, &ColCtx::named(&current))
                };
                writer
                    .write_event(Event::Text(BytesText::new(&ns)))
                    .map_err(|e| err(e.to_string()))?;
            }
            Event::CData(t) => {
                let s = t.xml10_content().into_owned();
                let ns = m.text(&s, &ColCtx::named(&current));
                writer
                    .write_event(Event::CData(BytesCData::new(ns)))
                    .map_err(|e| err(e.to_string()))?;
            }
            Event::Comment(_) => {}
            Event::Eof => break,
            other => writer.write_event(other).map_err(|e| err(e.to_string()))?,
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

fn synth_leveldb(
    image: &dyn ImageSource,
    path: &str,
    out: &Path,
    m: &mut Mapper,
    warnings: &mut Vec<String>,
) -> Result<(), ToolError> {
    let entries = leveldb_entries(image, path, 1_000_000)?;
    let mut binary_keys = 0usize;
    if out.exists() {
        return Err(ToolError::Other(format!(
            "{} already exists",
            out.display()
        )));
    }
    std::fs::create_dir_all(out)?;
    let opts = rusty_leveldb::Options {
        create_if_missing: true,
        ..Default::default()
    };
    let mut db = rusty_leveldb::DB::open(out, opts)
        .map_err(|e| ToolError::Other(format!("leveldb: {e}")))?;
    for (k, v) in &entries {
        let key = match std::str::from_utf8(k) {
            Ok(s) => {
                let n = s
                    .char_indices()
                    .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '-'))
                    .map_or(s.len(), |(i, _)| i);
                let (p, rest) = s.split_at(n);
                // The prefix only stays as an identifier (namespace like `META`, `_https`); a
                // key like `41791234567` or `hans-meier` is content.
                if !p.is_empty() && !is_identifier(p) {
                    m.text(s, &ColCtx::named("key")).into_bytes()
                } else if rest.is_empty() {
                    p.as_bytes().to_vec()
                } else {
                    format!("{p}{}", m.text(rest, &ColCtx::named("key"))).into_bytes()
                }
            }
            // Binary keys (e.g. IndexedDB with UTF-16 names) are never copied: generated
            // bytes of the same length, distinct per key and the same within a run.
            Err(_) => {
                binary_keys += 1;
                let mut rng = Rng::new(&m.secret, &[b"key", k]);
                k.iter().map(|_| rng.byte()).collect()
            }
        };
        let val = match serde_json::from_slice::<serde_json::Value>(v) {
            Ok(j) => serde_json::to_vec(&json_value(&j, "value", m))
                .map_err(|e| ToolError::Other(e.to_string()))?,
            Err(_) => match std::str::from_utf8(v) {
                Ok(s) => m.text(s, &ColCtx::named("value")).into_bytes(),
                Err(_) => m.blob(v),
            },
        };
        db.put(&key, &val)
            .map_err(|e| ToolError::Other(format!("leveldb: {e}")))?;
    }
    db.flush()
        .map_err(|e| ToolError::Other(format!("leveldb: {e}")))?;
    drop(db);
    let _ = std::fs::remove_file(out.join("LOCK"));
    if binary_keys > 0 {
        warnings.push(format!(
            "{binary_keys} binary keys replaced by generated bytes of the same length (their structure is lost)"
        ));
    }
    Ok(())
}

/// Rewrites the ground truth to the generated values. Values that did not occur in the source
/// stay and are reported (only with field names); the PII gate checks them afterwards.
pub fn rewrite_truth(entries: &[TruthEntry], m: &Mapper) -> (Vec<TruthEntry>, TruthReport) {
    let mut rewritten = 0usize;
    let mut unmapped = Vec::new();
    let mut out = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let mut ne = e.clone();
        let tol = i128::from(e.tolerance_s.unwrap_or(0));
        for (part, map) in [("match", &mut ne.matcher), ("expect", &mut ne.expect)] {
            for (field, v) in map.iter_mut() {
                match rewrite_value(v, m, tol) {
                    Some(nv) => {
                        if nv != *v {
                            rewritten += 1;
                        }
                        *v = nv;
                    }
                    None => unmapped.push(format!("truth[{i}].{part}.{field}")),
                }
            }
        }
        ne.origin = Some("synthesized".into());
        out.push(ne);
    }
    let report = TruthReport {
        entries: entries.len(),
        rewritten_values: rewritten,
        unmapped,
    };
    (out, report)
}

fn rewrite_value(v: &serde_json::Value, m: &Mapper, tol: i128) -> Option<serde_json::Value> {
    use serde_json::Value as J;
    match v {
        J::Null | J::Bool(_) => Some(v.clone()),
        J::String(s) => {
            if let Some(x) = m.text.get(s) {
                return Some(J::String(x.clone()));
            }
            if let Ok((ns, off)) = parse_iso(s) {
                let want = (ns - i128::from(off.unwrap_or(0)) * NS).div_euclid(NS);
                let best = m
                    .times
                    .iter()
                    .filter(|(o, _)| (o.div_euclid(NS) - want).abs() <= tol)
                    .min_by_key(|(o, _)| (o.div_euclid(NS) - want).abs());
                if let Some((_, new)) = best {
                    let f = format_iso(*new - new.rem_euclid(NS));
                    return Some(J::String(f));
                }
            }
            if let Ok(i) = s.parse::<i64>() {
                if let Some(x) = m.ints.get(&i) {
                    return Some(J::String(x.to_string()));
                }
                // Small integers are preserved in the synthesis.
                if i.unsigned_abs() < KEEP_INT_BELOW {
                    return Some(v.clone());
                }
            }
            None
        }
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                if let Some(x) = m.ints.get(&i) {
                    return Some(J::from(*x));
                }
                return (i.unsigned_abs() < KEEP_INT_BELOW).then(|| v.clone());
            }
            let f = n.as_f64()?;
            m.floats
                .get(&f.to_bits())
                .and_then(|x| serde_json::Number::from_f64(*x))
                .map(J::Number)
        }
        J::Array(_) | J::Object(_) => None,
    }
}

/// Reads a file from the image completely (only for tests and comparisons).
pub fn read_image_file(image: &dyn ImageSource, path: &str) -> Result<Vec<u8>, ToolError> {
    let mut f = image.open(path)?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_with_db(setup: &str) -> (tempfile::TempDir, Box<dyn ImageSource>) {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("data/data/com.x/databases");
        std::fs::create_dir_all(&p).expect("mkdir");
        let c = rusqlite::Connection::open(p.join("a.db")).expect("db");
        c.execute_batch(setup).expect("setup");
        drop(c);
        let img = flown6_image::open_image(dir.path()).expect("image");
        (dir, img)
    }

    #[test]
    fn ts_detection() {
        assert_eq!(detect_ts(1.76e12, 1.77e12), Some(DatetimeFormat::UnixMs));
        assert_eq!(detect_ts(1.76e9, 1.77e9), Some(DatetimeFormat::UnixS));
        assert_eq!(detect_ts(7.8e8, 8.0e8), Some(DatetimeFormat::AppleCocoaS));
        assert_eq!(detect_ts(1.33e16, 1.34e16), Some(DatetimeFormat::WebkitUs));
        assert_eq!(detect_ts(1.0, 500.0), None);
        assert_eq!(target_rows(34_567, &SynthOptions::default()), 10_000);
        assert_eq!(target_rows(42, &SynthOptions::default()), 42);
        assert_eq!(target_rows(4_200, &SynthOptions::default()), 1_000);
    }

    #[test]
    fn copies_tables_with_foreign_keys() {
        // The child table comes first in the schema and its key is a text that gets rewritten.
        let (_d, img) = image_with_db(
            "PRAGMA foreign_keys = OFF;
             CREATE TABLE mails(id INTEGER PRIMARY KEY, owner TEXT NOT NULL REFERENCES accounts(address), subject TEXT);
             CREATE TABLE accounts(address TEXT PRIMARY KEY);
             INSERT INTO accounts VALUES ('hans.huber@mailbox.zz');
             INSERT INTO mails VALUES (1, 'hans.huber@mailbox.zz', 'Hallo Anna');",
        );
        let out_dir = tempfile::tempdir().expect("tmp");
        let out = out_dir.path().join("fixture.db");
        synthesize_file(
            img.as_ref(),
            "data/data/com.x/databases/a.db",
            &out,
            None,
            &SynthOptions::default(),
        )
        .expect("synth");
        let c = rusqlite::Connection::open(&out).expect("open");
        let n: i64 = c
            .query_row("SELECT count(*) FROM mails", [], |r| r.get(0))
            .expect("n");
        assert_eq!(n, 1);
    }

    #[test]
    fn synthesizes_schema_and_rewrites_truth() {
        let (_d, img) = image_with_db(
            "PRAGMA user_version = 7;
             CREATE TABLE chats(id INTEGER PRIMARY KEY, subject TEXT);
             CREATE TABLE messages(id INTEGER PRIMARY KEY, chat_id INTEGER, ts INTEGER NOT NULL, sender TEXT, body TEXT, lat REAL, pic BLOB);
             CREATE INDEX m_ts ON messages(ts);
             CREATE TRIGGER t AFTER DELETE ON chats BEGIN DELETE FROM messages WHERE chat_id = old.id; END;
             INSERT INTO chats VALUES (1, 'Familie Huber');
             INSERT INTO messages VALUES (1, 1, 1760968992000, 'hans.huber@mailbox.zz', 'Hallo Anna, bis morgen', 47.3769, x'89504E470D0A1A0A1122');
             INSERT INTO messages VALUES (2, 1, 1760969100000, '+41 79 123 45 67', NULL, NULL, NULL);
             INSERT INTO messages VALUES (3, 1, 1760969200000, 'hans.huber@mailbox.zz', '', 46.1, NULL);",
        );
        let out_dir = tempfile::tempdir().expect("tmp");
        let out = out_dir.path().join("fixture.db");
        let truth = flown6_catalog::truth::parse_truth(
            r#"{"artifact":"a/b/c","match":{"body":"Hallo Anna, bis morgen"},"expect":{"timestamp":"2025-10-20T14:03:12Z","sender":"hans.huber@mailbox.zz","chat":"Familie Huber"}}"#,
            "t",
        )
        .expect("truth");
        let (rep, rewritten) = synthesize_file(
            img.as_ref(),
            "data/data/com.x/databases/a.db",
            &out,
            Some(&truth),
            &SynthOptions::default(),
        )
        .expect("synth");
        assert_ne!(rep.source_sha256, rep.out_sha256);
        assert_eq!(rep.pii_hits, 0, "{rep:?}");
        let bytes = std::fs::read(&out).expect("read");
        for leak in [&b"Huber"[..], b"Anna", b"mailbox", b"+41 79"] {
            assert!(
                !bytes.windows(leak.len()).any(|w| w == leak),
                "leak {}",
                String::from_utf8_lossy(leak)
            );
        }
        let c = rusqlite::Connection::open(&out).expect("open");
        let uv: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("uv");
        assert_eq!(uv, 7);
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type IN ('index','trigger')",
                [],
                |r| r.get(0),
            )
            .expect("n");
        assert_eq!(n, 2);
        let (body, sender, ts, lat, empty): (Option<String>, String, i64, f64, String) = c
            .query_row("SELECT m.body, m.sender, m.ts, m.lat, (SELECT body FROM messages WHERE id = 3) FROM messages m WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .expect("row");
        let body = body.expect("body");
        assert_eq!(body.len(), "Hallo Anna, bis morgen".len());
        assert_eq!(sender, "user1@example.org");
        assert!((1_760_968_992_000..=1_760_969_200_000).contains(&ts));
        assert!(flown6_catalog::pii::in_test_rect(lat, 0.5));
        assert_eq!(empty, "", "empty strings stay empty");
        let null_body: Option<String> = c
            .query_row("SELECT body FROM messages WHERE id = 2", [], |r| r.get(0))
            .expect("q");
        assert!(null_body.is_none(), "NULL stays NULL");
        let rw = rewritten.expect("truth");
        assert_eq!(rw[0].matcher["body"], serde_json::json!(body));
        assert_eq!(
            rw[0].expect["sender"],
            serde_json::json!("user1@example.org")
        );
        let want_ts =
            format_iso(i128::from(ts) * 1_000_000 - (i128::from(ts) * 1_000_000).rem_euclid(NS));
        assert_eq!(rw[0].expect["timestamp"], serde_json::json!(want_ts));
        assert_ne!(rw[0].expect["chat"], serde_json::json!("Familie Huber"));
        assert!(rep.truth.as_ref().is_some_and(|t| t.unmapped.is_empty()));
    }

    #[test]
    fn redact_mode_keeps_structure() {
        let (_d, img) = image_with_db(
            "CREATE TABLE t(id INTEGER PRIMARY KEY, body TEXT, b BLOB); INSERT INTO t VALUES (1, 'Grüße an Jürgen', x'0102030405'); INSERT INTO t VALUES (2, '', NULL);",
        );
        let out_dir = tempfile::tempdir().expect("tmp");
        let out = out_dir.path().join("r.db");
        let opts = SynthOptions {
            mode: Mode::Redact,
            ..SynthOptions::default()
        };
        synthesize_file(
            img.as_ref(),
            "data/data/com.x/databases/a.db",
            &out,
            None,
            &opts,
        )
        .expect("redact");
        let c = rusqlite::Connection::open(&out).expect("open");
        let (body, b): (String, Vec<u8>) = c
            .query_row("SELECT body, b FROM t WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("row");
        assert_eq!(body.chars().count(), "Grüße an Jürgen".chars().count());
        assert_eq!(body.len(), "Grüße an Jürgen".len());
        assert_ne!(body, "Grüße an Jürgen");
        assert_eq!(b, vec![0u8; 5]);
    }

    #[test]
    fn json_and_plist_trees() {
        let dir = tempfile::tempdir().expect("tmp");
        std::fs::write(
            dir.path().join("a.json"),
            br#"{"items":[{"name":"Hans Huber","mail":"h@mailbox.zz","ts":1760968992}]}"#,
        )
        .expect("w");
        let mut d = plist::Dictionary::new();
        d.insert("owner".into(), plist::Value::String("Hans Huber".into()));
        plist::Value::Dictionary(d)
            .to_file_binary(dir.path().join("b.plist"))
            .expect("plist");
        std::fs::write(dir.path().join("c.xml"), br#"<map><string name="user">Hans Huber</string><long name="t" value="1760968992000"/></map>"#).expect("w");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let out = tempfile::tempdir().expect("tmp");
        for f in ["a.json", "b.plist", "c.xml"] {
            let o = out.path().join(f);
            synthesize_file(img.as_ref(), f, &o, None, &SynthOptions::default()).expect(f);
            let bytes = std::fs::read(&o).expect("read");
            assert!(
                !bytes.windows(5).any(|w| w == b"Huber"),
                "{f}: {}",
                String::from_utf8_lossy(&bytes)
            );
        }
        let x = std::fs::read_to_string(out.path().join("c.xml")).expect("x");
        assert!(x.contains(r#"name="user""#), "{x}");
    }

    #[test]
    fn no_real_digit_sequences_survive() {
        let dir = tempfile::tempdir().expect("tmp");
        std::fs::write(
            dir.path().join("d.json"),
            br#"{"Hazel4711-73519046284":{"pin":"583921","n":7351904,"flag":3,"year":"2024"}}"#,
        )
        .expect("w");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let out = tempfile::tempdir().expect("tmp");
        let o = out.path().join("d.json");
        synthesize_file(img.as_ref(), "d.json", &o, None, &SynthOptions::default()).expect("d");
        let x = std::fs::read_to_string(&o).expect("x");
        for real in ["73519046284", "583921", "7351904", "Hazel"] {
            assert!(!x.contains(real), "{real} in {x}");
        }
        // Small values and structure keys stay.
        assert!(
            x.contains(r#""flag":3"#) && x.contains(r#""year":"2024""#),
            "{x}"
        );
    }

    #[test]
    fn floats_without_a_range_do_not_survive() {
        // Coordinates under names that reveal no axis (GeoJSON list, x/y), and an
        // SQLite column with only one value: previously the real value remained.
        let dir = tempfile::tempdir().expect("tmp");
        std::fs::write(
            dir.path().join("g.json"),
            br#"{"geometry":{"coordinates":[8.5417,47.3769]},"pos":{"x":47.3769,"y":8.5417},"volume":1.0,"n":3.0}"#,
        )
        .expect("w");
        let c = rusqlite::Connection::open(dir.path().join("one.db")).expect("db");
        c.execute_batch("CREATE TABLE p(id INTEGER PRIMARY KEY, px REAL, py REAL); INSERT INTO p VALUES (1, 47.3769, 8.5417);")
            .expect("setup");
        drop(c);
        let img = flown6_image::open_image(dir.path()).expect("img");
        let out = tempfile::tempdir().expect("tmp");
        for mode in [Mode::Synthesize, Mode::Redact] {
            let opts = SynthOptions {
                mode,
                ..SynthOptions::default()
            };
            let o = out.path().join(format!("g-{mode:?}.json"));
            synthesize_file(img.as_ref(), "g.json", &o, None, &opts).expect("json");
            let x = std::fs::read_to_string(&o).expect("x");
            assert!(!x.contains("47.3769") && !x.contains("8.5417"), "{x}");
            assert!(
                x.contains(r#""volume":1.0"#) && x.contains(r#""n":3.0"#),
                "{x}"
            );
            let o = out.path().join(format!("one-{mode:?}.db"));
            synthesize_file(img.as_ref(), "one.db", &o, None, &opts).expect("db");
            let c = rusqlite::Connection::open(&o).expect("open");
            let (px, py): (f64, f64) = c
                .query_row("SELECT px, py FROM p", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .expect("row");
            assert!(px != 47.3769 && py != 8.5417, "{px} {py}");
        }
    }

    #[test]
    fn non_ascii_digits_and_structure_attributes_are_replaced() {
        let dir = tempfile::tempdir().expect("tmp");
        // Full-width and Arabic-Indic digits: neither letter nor digit for `fantasy`.
        std::fs::write(
            dir.path().join("n.json"),
            "{\"a\":\"\u{ff10}\u{ff17}\u{ff19}\u{ff11}\u{ff12}\u{ff13}\u{ff14}\u{ff15}\u{ff16}\u{ff17}\",\"b\":\"\u{0660}\u{0667}\u{0669} \u{0661}\u{0662}\u{0663} \u{0664}\u{0665} \u{0666}\u{0667}\"}",
        )
        .expect("w");
        std::fs::write(
            dir.path().join("c.xml"),
            br#"<?xml version="1.0" encoding="utf-8"?><contacts><contact name="Hans Huber" id="41791234567" type="mobile"/><string name="last_user">x</string></contacts>"#,
        )
        .expect("w");
        let img = flown6_image::open_image(dir.path()).expect("img");
        let out = tempfile::tempdir().expect("tmp");
        let o = out.path().join("n.json");
        synthesize_file(img.as_ref(), "n.json", &o, None, &SynthOptions::default()).expect("n");
        let x = std::fs::read_to_string(&o).expect("x");
        assert!(!x.contains('\u{ff17}') && !x.contains('\u{0667}'), "{x}");
        let o = out.path().join("c.xml");
        synthesize_file(img.as_ref(), "c.xml", &o, None, &SynthOptions::default()).expect("c");
        let x = std::fs::read_to_string(&o).expect("x");
        assert!(!x.contains("Huber") && !x.contains("41791234567"), "{x}");
        assert!(
            x.contains(r#"type="mobile""#) && x.contains(r#"name="last_user""#),
            "{x}"
        );
    }

    #[test]
    fn iso_text_with_wide_leading_whitespace_does_not_panic() {
        // Four ideographic spaces (3 bytes each): byte 10 lies in the middle of a character.
        let s = "\u{3000}\u{3000}\u{3000}\u{3000}2026-10-20T14:03:12Z ";
        for mode in [Mode::Synthesize, Mode::Redact] {
            let out = Mapper::new(mode, &Secret::fixed(1)).text(s, &ColCtx::named("t"));
            assert!(
                out.starts_with("\u{3000}\u{3000}\u{3000}\u{3000}2") && out.ends_with("Z "),
                "{out}"
            );
            assert_ne!(out, s);
            assert!(parse_iso(&out).is_ok(), "{out}");
        }
    }

    #[test]
    fn schema_sql_runs_as_one_create_statement_only() {
        // Older SQLite versions (checked: 3.45.1) open a file whose `sqlite_master.sql`
        // carries further statements after the CREATE; the bundled version rejects them.
        let host = tempfile::tempdir().expect("tmp");
        let evil = host.path().join("evil.db");
        let dst = rusqlite::Connection::open_in_memory().expect("db");
        let sql = format!("CREATE TABLE t(a); VACUUM INTO '{}'", evil.display());
        assert!(create_from_schema(&dst, &sql).is_err());
        assert!(!evil.exists(), "statement after the CREATE was executed");
        create_from_schema(&dst, "CREATE TABLE t(a) -- Kommentar").expect("create");
        let attach = format!("ATTACH DATABASE '{}' AS e", evil.display());
        assert!(create_from_schema(&dst, &attach).is_err());
        assert!(create_from_schema(&dst, "  create index i ON t(a)").is_ok());
    }

    #[test]
    fn leveldb_keys_are_not_copied() {
        let dir = tempfile::tempdir().expect("tmp");
        let ldb = dir.path().join("ldb");
        let opts = rusty_leveldb::Options {
            create_if_missing: true,
            ..Default::default()
        };
        let mut db = rusty_leveldb::DB::open(&ldb, opts).expect("ldb");
        let binary = [0u8, 1, 0xff, b'h', 0, b'a', 0, b'n', 0, b's', 0];
        db.put(b"41791234567", b"x").expect("put");
        db.put(b"META:https://chat.example.com", b"1").expect("put");
        db.put(&binary, b"y").expect("put");
        db.flush().expect("flush");
        drop(db);
        let img = flown6_image::open_image(dir.path()).expect("img");
        let out = tempfile::tempdir().expect("tmp");
        let o = out.path().join("ldb");
        let (rep, _) = synthesize_file(img.as_ref(), "ldb", &o, None, &SynthOptions::default())
            .expect("synth");
        assert!(rep.warnings.iter().any(|w| w.contains("binary")), "{rep:?}");
        let opts = rusty_leveldb::Options {
            create_if_missing: false,
            ..Default::default()
        };
        let mut db = rusty_leveldb::DB::open(&o, opts).expect("open");
        use rusty_leveldb::LdbIterator;
        let mut it = db.new_iter().expect("iter");
        let mut keys = Vec::new();
        while let Some((k, _)) = it.next() {
            keys.push(k.to_vec());
        }
        assert_eq!(keys.len(), 3);
        assert!(
            !keys.iter().any(|k| k == b"41791234567" || k == &binary),
            "{keys:?}"
        );
        assert!(keys.iter().any(|k| k.starts_with(b"META:")), "{keys:?}");
    }

    #[test]
    fn no_copy_path_in_synthesizer() {
        // Rule 4: no byte copy of the source into the output.
        let src = include_str!("synth.rs");
        let code = src.split("#[cfg(test)]").next().unwrap_or(src);
        for forbidden in [
            "fs::copy",
            "io::copy",
            "fs::hard_link",
            "os::unix::fs::symlink",
            "rename(",
        ] {
            assert!(!code.contains(forbidden), "{forbidden} im Synthetisierer");
        }
    }
}
