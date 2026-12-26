//! List matching (ADR 0019): hash lists and keyword lists in the sidecar `case.notes.db`, matching
//! against the case file, precomputed hits.
//!
//! - **Hash lists** (`kind = hash`) contain MD5, SHA-1 or SHA-256 values. Formats: one line
//!   per value (`lines`), CSV with a header row (`csv`), NSRL RDS (`nsrl`, SQLite from version 3 or the
//!   CSV file `NSRLFile.txt` of older versions) and VICS JSON (`vics`). Hits are files
//!   (`list_file_hits`, per SHA-256 of the case file) and records derived from them (`list_hits`): a
//!   record matches if one of its media matches or if it itself describes a file of the
//!   file system (descriptions `<platform>/filesystem/…`). A database from which
//!   a thousand messages come does not make every message a hit.
//! - **Keyword lists** (`kind = keyword`): terms (full-text search like the viewer's search) and
//!   regular expressions (`/…/` or `re:…`) over the data of the records.
//! - **Known images** (`kind = pdq`): PDQ hashes (64 hex characters), hits up to distance 31 via
//!   the similarity index (ADR 0019, section PDQ).
//!
//! The **effect** (`policy`) decides what a hit means in the viewer: `alert` highlights,
//! `known` (known, harmless) can be hidden, `block` blocks showing the media
//! like a hash set next to the case file.
//!
//! Entries of NSRL lists are not copied (hundreds of millions of rows); matching reads the
//! file anew on every run, only the hits are stored.

use crate::notes::Notes;
use crate::{CaseError, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lists (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  kind TEXT NOT NULL,
  policy TEXT NOT NULL,
  format TEXT NOT NULL,
  source TEXT,
  source_sha256 TEXT,
  source_size INTEGER,
  entries INTEGER NOT NULL DEFAULT 0,
  rejected INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'new',
  error TEXT,
  matched_at INTEGER,
  matched_case TEXT,
  file_hits INTEGER NOT NULL DEFAULT 0,
  hits INTEGER NOT NULL DEFAULT 0,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS list_entries (
  list_id INTEGER NOT NULL REFERENCES lists(id) ON DELETE CASCADE,
  algo TEXT NOT NULL,
  value TEXT NOT NULL,
  category TEXT,
  label TEXT
);
CREATE INDEX IF NOT EXISTS list_entries_list ON list_entries(list_id);
CREATE TABLE IF NOT EXISTS list_file_hits (
  list_id INTEGER NOT NULL REFERENCES lists(id) ON DELETE CASCADE,
  sha256 TEXT NOT NULL,
  algo TEXT NOT NULL,
  value TEXT NOT NULL,
  category TEXT,
  label TEXT,
  distance INTEGER
);
CREATE INDEX IF NOT EXISTS list_file_hits_sha ON list_file_hits(sha256);
CREATE INDEX IF NOT EXISTS list_file_hits_list ON list_file_hits(list_id, value);
CREATE TABLE IF NOT EXISTS list_hits (
  list_id INTEGER NOT NULL REFERENCES lists(id) ON DELETE CASCADE,
  record_key TEXT NOT NULL,
  value TEXT NOT NULL,
  category TEXT,
  distance INTEGER
);
CREATE INDEX IF NOT EXISTS list_hits_key ON list_hits(record_key);
CREATE INDEX IF NOT EXISTS list_hits_list ON list_hits(list_id, value);
"#;

/// Maximum number of values of a pasted or imported list (except NSRL).
pub const MAX_ENTRIES: usize = 5_000_000;
/// Maximum number of terms of a keyword list.
pub const MAX_TERMS: usize = 2_000;
/// PDQ distance up to which an image counts as a hit of a PDQ list.
pub const PDQ_MATCH_DISTANCE: u32 = 31;

/// Id for a new list: never one a deleted list had. A reused id would make the activity log
/// ambiguous (`list:2` once for each list) and let a data filter saved for the deleted list show
/// the hits of the new one. The highest id handed out is kept in `meta`; sidecars from before
/// that take it from the activity log (append-only, so every `list.create` is still there).
fn next_list_id(c: &Connection) -> Result<i64> {
    let kept: Option<i64> = c
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'lists_last_id'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let last = match kept {
        Some(v) => v,
        None => c.query_row(
            "SELECT COALESCE(MAX(CAST(substr(target, 6) AS INTEGER)), 0) FROM activity \
             WHERE action = 'list.create' AND target LIKE 'list:%'",
            [],
            |r| r.get(0),
        )?,
    };
    let max: i64 = c.query_row("SELECT COALESCE(MAX(id), 0) FROM lists", [], |r| r.get(0))?;
    Ok(last.max(max) + 1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Hash,
    Keyword,
    Pdq,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "hash" => Some(Kind::Hash),
            "keyword" => Some(Kind::Keyword),
            "pdq" => Some(Kind::Pdq),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Hash => "hash",
            Kind::Keyword => "keyword",
            Kind::Pdq => "pdq",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    Alert,
    Known,
    Block,
}

impl Policy {
    pub fn parse(s: &str) -> Option<Policy> {
        match s {
            "alert" => Some(Policy::Alert),
            "known" => Some(Policy::Known),
            "block" => Some(Policy::Block),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Policy::Alert => "alert",
            Policy::Known => "known",
            Policy::Block => "block",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Lines,
    Csv,
    Nsrl,
    Vics,
}

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        match s {
            "lines" => Some(Format::Lines),
            "csv" => Some(Format::Csv),
            "nsrl" => Some(Format::Nsrl),
            "vics" => Some(Format::Vics),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Format::Lines => "lines",
            Format::Csv => "csv",
            Format::Nsrl => "nsrl",
            Format::Vics => "vics",
        }
    }
}

/// A list entry. `algo`: `md5`, `sha1`, `sha256`, `pdq`, `term` or `regex`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub algo: String,
    pub value: String,
    pub category: Option<String>,
    pub label: Option<String>,
}

/// Result of reading in: valid entries, number and examples of the rejected lines.
#[derive(Debug, Default, Serialize)]
pub struct Parsed {
    pub entries: Vec<Entry>,
    pub rejected: usize,
    /// At most 20 rejected lines (shortened), so the UI can show what did not work.
    pub rejected_samples: Vec<String>,
}

/// Receiver of the entries while a list is read: counts, keeps examples of rejected lines and
/// hands every valid entry on (collected, inserted into the sidecar or only counted), so that
/// a large list never has to be held in memory as a whole.
struct Sink<'a> {
    emit: &'a mut dyn FnMut(Entry) -> Result<()>,
    count: usize,
    rejected: usize,
    rejected_samples: Vec<String>,
}

impl<'a> Sink<'a> {
    fn new(emit: &'a mut dyn FnMut(Entry) -> Result<()>) -> Sink<'a> {
        Sink {
            emit,
            count: 0,
            rejected: 0,
            rejected_samples: Vec::new(),
        }
    }

    fn reject(&mut self, line: &str) {
        self.rejected += 1;
        if self.rejected_samples.len() < 20 {
            self.rejected_samples.push(line.chars().take(80).collect());
        }
    }

    fn entry(&mut self, e: Entry) -> Result<()> {
        self.count += 1;
        (self.emit)(e)
    }

    fn summary(&self) -> Summary {
        Summary {
            entries: self.count,
            rejected: self.rejected,
            rejected_samples: self.rejected_samples.clone(),
        }
    }
}

/// Receiver of one entry while a list is read or stored.
type Emit<'a> = &'a mut dyn FnMut(Entry) -> Result<()>;

/// Runs a reader into a [`Parsed`] (all entries in memory; for small lists and tests).
fn collect(run: impl FnOnce(&mut Sink<'_>) -> Result<()>) -> Result<Parsed> {
    let mut entries = Vec::new();
    let mut emit = |e: Entry| {
        entries.push(e);
        Ok(())
    };
    let mut sink = Sink::new(&mut emit);
    run(&mut sink)?;
    let (rejected, rejected_samples) = (sink.rejected, std::mem::take(&mut sink.rejected_samples));
    Ok(Parsed {
        entries,
        rejected,
        rejected_samples,
    })
}

/// Counts of a read list: valid entries, rejected lines and examples of them.
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub entries: usize,
    pub rejected: usize,
    /// At most 20 rejected lines (shortened), so the UI can show what did not work.
    pub rejected_samples: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListInfo {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub policy: String,
    pub format: String,
    pub source: Option<String>,
    pub source_sha256: Option<String>,
    pub entries: i64,
    pub rejected: i64,
    pub status: String,
    pub error: Option<String>,
    pub matched_at: Option<i64>,
    pub matched_case: Option<String>,
    pub file_hits: i64,
    pub hits: i64,
    pub author: String,
    pub created_at: i64,
}

/// Algorithm of a hash value by its length; `None` = not a hash.
pub fn hash_algo(v: &str) -> Option<&'static str> {
    if !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match v.len() {
        32 => Some("md5"),
        40 => Some("sha1"),
        64 => Some("sha256"),
        _ => None,
    }
}

fn clean(s: &str) -> &str {
    s.trim().trim_matches('"').trim()
}

fn opt(s: Option<&str>) -> Option<String> {
    s.map(clean).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Detects the format from the start of the file: SQLite (NSRL RDS 3), JSON (VICS), CSV with a header row
/// (NSRL RDS 2 by `"SHA-1","MD5"`, otherwise generic CSV with a hash column), otherwise lines.
pub fn detect_format(head: &[u8]) -> Format {
    if head.starts_with(b"SQLite format 3\0") {
        return Format::Nsrl;
    }
    let text = String::from_utf8_lossy(head);
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        return Format::Vics;
    }
    let first = t.lines().next().unwrap_or("").to_ascii_lowercase();
    if first.starts_with("\"sha-1\",\"md5\"") {
        return Format::Nsrl;
    }
    let cols = split_csv(&first);
    if cols.len() > 1 && cols.iter().any(|c| hash_column(c).is_some()) {
        return Format::Csv;
    }
    Format::Lines
}

/// Column name → hash algorithm (`MD5`, `SHA-1`, `sha_256`, `SHA256` …).
fn hash_column(name: &str) -> Option<&'static str> {
    let n: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    match n.as_str() {
        "md5" | "md5hash" => Some("md5"),
        "sha1" | "sha1hash" => Some("sha1"),
        "sha256" | "sha256hash" => Some("sha256"),
        "pdq" | "pdqhash" => Some("pdq"),
        _ => None,
    }
}

fn label_column(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    matches!(
        n.as_str(),
        "name" | "filename" | "file_name" | "label" | "bezeichnung" | "description" | "path"
    )
}

fn category_column(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    matches!(n.as_str(), "category" | "kategorie" | "class" | "klasse")
}

/// Simple CSV: separator `,` or `;` (the more frequent one in the line), quotes with `""`.
pub fn split_csv(line: &str) -> Vec<String> {
    let sep = if line.matches(';').count() > line.matches(',').count() {
        ';'
    } else {
        ','
    };
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == sep && !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().map(|s| s.trim().to_string()).collect()
}

/// Lines of a list file (without line ending). Invalid UTF-8 is replaced by U+FFFD: it occurs
/// in labels (file names in Latin-1, e.g. in `NSRLFile.txt`) and must not abort the
/// import; hash values are ASCII and stay unaffected.
fn lossy_lines(data: impl Read) -> impl Iterator<Item = std::io::Result<String>> {
    let mut r = BufReader::new(data);
    std::iter::from_fn(move || {
        let mut buf = Vec::new();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) => None,
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                }
                Some(Ok(String::from_utf8(buf).unwrap_or_else(|e| {
                    String::from_utf8_lossy(e.as_bytes()).into_owned()
                })))
            }
            Err(e) => Some(Err(e)),
        }
    })
}

/// Reads a hash or PDQ list in the format `lines`, `csv` or `vics`. Comments (`#`) and
/// empty lines do not count. `lines`: the first field (up to space, tab, `,` or `;`) is the
/// value, the rest the label.
pub fn parse_hash_list(kind: Kind, format: Format, data: impl Read) -> Result<Parsed> {
    collect(|p| parse_hash_into(kind, format, data, p))
}

fn parse_hash_into(kind: Kind, format: Format, data: impl Read, p: &mut Sink<'_>) -> Result<()> {
    let want = |algo: &str| match kind {
        Kind::Pdq => algo == "pdq",
        _ => algo != "pdq",
    };
    match format {
        Format::Vics => {
            // Buffered: `from_reader` reads byte by byte; on a file that would be one system call per byte.
            let v: serde_json::Value = serde_json::from_reader(BufReader::new(data))
                .map_err(|e| CaseError::Other(format!("VICS JSON not readable: {e}")))?;
            let mut media = vec![];
            collect_vics_media(&v, &mut media);
            for m in media {
                let Some(obj) = m.as_object() else { continue };
                let get = |k: &str| {
                    obj.iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case(k))
                        .map(|(_, v)| v)
                };
                let text = |k: &str| {
                    get(k).and_then(|v| match v {
                        serde_json::Value::String(s) => Some(s.trim().to_string()),
                        serde_json::Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                };
                let category = text("Category").filter(|s| !s.is_empty());
                let label = text("Name")
                    .or_else(|| text("FileName"))
                    .or_else(|| text("RelativeFilePath"))
                    .filter(|s| !s.is_empty());
                let mut any = false;
                for (key, algo) in [("SHA256", "sha256"), ("SHA1", "sha1"), ("MD5", "md5")] {
                    if !want(algo) {
                        continue;
                    }
                    if let Some(h) = text(key).map(|s| s.to_ascii_lowercase())
                        && hash_algo(&h) == Some(algo)
                    {
                        any = true;
                        push(p, algo, h, category.clone(), label.clone())?;
                    }
                }
                if kind == Kind::Pdq
                    && let Some(h) = text("PDQ").map(|s| s.to_ascii_lowercase())
                    && is_pdq(&h)
                {
                    any = true;
                    push(p, "pdq", h, category.clone(), label.clone())?;
                }
                if !any {
                    p.reject(&serde_json::to_string(&m).unwrap_or_default());
                }
            }
        }
        Format::Csv => {
            let mut lines = lossy_lines(data);
            let header = loop {
                match lines.next() {
                    Some(l) => {
                        let l = l?;
                        let t = l.trim_start_matches('\u{feff}').trim();
                        if !t.is_empty() && !t.starts_with('#') {
                            break split_csv(t);
                        }
                    }
                    None => return Ok(()),
                }
            };
            let hashes: Vec<(usize, &str)> = header
                .iter()
                .enumerate()
                .filter_map(|(i, c)| hash_column(c).filter(|a| want(a)).map(|a| (i, a)))
                .collect();
            if hashes.is_empty() {
                return Err(CaseError::Other(
                    "CSV without a column MD5, SHA-1, SHA-256 or PDQ in the header row".into(),
                ));
            }
            let label = header.iter().position(|c| label_column(c));
            let category = header.iter().position(|c| category_column(c));
            for l in lines {
                let l = l?;
                let t = l.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                let cols = split_csv(t);
                let lab = label.and_then(|i| opt(cols.get(i).map(String::as_str)));
                let cat = category.and_then(|i| opt(cols.get(i).map(String::as_str)));
                let mut any = false;
                for (i, algo) in &hashes {
                    let Some(v) = cols.get(*i).map(|s| clean(s).to_ascii_lowercase()) else {
                        continue;
                    };
                    let ok = if *algo == "pdq" {
                        is_pdq(&v)
                    } else {
                        hash_algo(&v) == Some(algo)
                    };
                    if ok {
                        any = true;
                        push(p, algo, v, cat.clone(), lab.clone())?;
                    }
                }
                if !any {
                    p.reject(t);
                }
            }
        }
        Format::Lines => {
            for l in lossy_lines(data) {
                let l = l?;
                let t = l.trim_start_matches('\u{feff}').trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                let (first, rest) = match t.find([' ', '\t', ',', ';']) {
                    Some(i) => (&t[..i], t[i + 1..].trim()),
                    None => (t, ""),
                };
                let v = clean(first).to_ascii_lowercase();
                let algo = if kind == Kind::Pdq {
                    is_pdq(&v).then_some("pdq")
                } else {
                    hash_algo(&v)
                };
                match algo {
                    Some(a) => push(p, a, v, None, opt(Some(rest)))?,
                    None => p.reject(t),
                }
            }
        }
        Format::Nsrl => {
            return Err(CaseError::Other(
                "NSRL lists are not read in, but read during matching".into(),
            ));
        }
    }
    Ok(())
}

fn push(
    p: &mut Sink<'_>,
    algo: &str,
    value: String,
    category: Option<String>,
    label: Option<String>,
) -> Result<()> {
    if p.count >= MAX_ENTRIES {
        return Err(CaseError::Other(format!(
            "List too large: more than {MAX_ENTRIES} values"
        )));
    }
    p.entry(Entry {
        algo: algo.into(),
        value,
        category,
        label,
    })
}

fn is_pdq(v: &str) -> bool {
    v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Collects the media entries of a VICS document: `value[].Media[]`, `Media[]` or an array
/// of media directly (objects with a hash field).
fn collect_vics_media<'v>(v: &'v serde_json::Value, out: &mut Vec<&'v serde_json::Value>) {
    let has_hash = |x: &serde_json::Value| {
        x.as_object().is_some_and(|o| {
            o.keys().any(|k| {
                ["md5", "sha1", "sha256", "pdq"].contains(&k.to_ascii_lowercase().as_str())
            })
        })
    };
    match v {
        serde_json::Value::Array(a) => {
            for x in a {
                if has_hash(x) {
                    out.push(x);
                } else {
                    collect_vics_media(x, out);
                }
            }
        }
        serde_json::Value::Object(o) => {
            for (k, x) in o {
                if k.eq_ignore_ascii_case("media") {
                    // All media count, also those without a hash (rejected, not overlooked).
                    match x {
                        serde_json::Value::Array(a) => {
                            out.extend(a.iter().filter(|m| m.is_object()))
                        }
                        other => collect_vics_media(other, out),
                    }
                } else if k.eq_ignore_ascii_case("value") {
                    collect_vics_media(x, out);
                }
            }
        }
        _ => {}
    }
}

/// Reads a keyword list: one term per line; `/…/` or `re:…` are regular expressions
/// (case-insensitive). Optionally a label follows after a tab.
/// The file must be UTF-8: a term in a different encoding would otherwise silently search for something else.
pub fn parse_keyword_list(data: impl Read) -> Result<Parsed> {
    collect(|p| parse_keyword_into(data, p))
}

fn parse_keyword_into(data: impl Read, p: &mut Sink<'_>) -> Result<()> {
    for l in BufReader::new(data).lines() {
        let l = l?;
        let t = l.trim_start_matches('\u{feff}').trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let (term, label) = match t.split_once('\t') {
            Some((a, b)) => (a.trim(), opt(Some(b))),
            None => (t, None),
        };
        let regex = term.strip_prefix("re:").map(str::trim).or_else(|| {
            (term.len() > 2 && term.starts_with('/') && term.ends_with('/'))
                .then(|| &term[1..term.len() - 1])
        });
        if let Some(re) = regex {
            // An empty expression (`re:` alone) would match every record.
            if re.is_empty()
                || regex::RegexBuilder::new(re)
                    .case_insensitive(true)
                    .size_limit(1 << 20)
                    .build()
                    .is_err()
            {
                p.reject(t);
                continue;
            }
            p.entry(Entry {
                algo: "regex".into(),
                value: re.into(),
                category: None,
                label,
            })?;
        } else if term.chars().any(char::is_alphanumeric) {
            p.entry(Entry {
                algo: "term".into(),
                value: term.into(),
                category: None,
                label,
            })?;
        } else {
            p.reject(t);
        }
        if p.count > MAX_TERMS {
            return Err(CaseError::Other(format!(
                "Keyword list too large: more than {MAX_TERMS} terms"
            )));
        }
    }
    Ok(())
}

/// Read-in source of a list: format, counts (none for NSRL), origin.
///
/// The entries themselves are not held: [`Notes::set_entries_from`] reads the source a second
/// time and inserts them while reading, so lists with millions of values need little memory.
/// A file that changed in between is refused (SHA-256 of both passes).
#[derive(Debug)]
pub struct ListSource {
    pub format: Format,
    pub summary: Option<Summary>,
    pub path: Option<String>,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    kind: Kind,
    input: Input,
}

/// Where the entries of a [`ListSource`] are read from on storing.
#[derive(Debug)]
enum Input {
    /// NSRL: nothing is read in.
    None,
    Text(String),
    /// File and SHA-256 of its content at the first pass.
    File(std::path::PathBuf, [u8; 32]),
}

/// Files up to this size are hashed for the origin (SHA-256).
pub const HASH_SOURCE_MAX: u64 = 2 << 30;

fn parse_any_into(kind: Kind, format: Format, data: impl Read, p: &mut Sink<'_>) -> Result<()> {
    match kind {
        Kind::Keyword => parse_keyword_into(data, p),
        _ => parse_hash_into(kind, format, data, p),
    }
}

/// Reader that computes the SHA-256 of everything read through it.
struct Hashing<R> {
    inner: R,
    sha: sha2::Sha256,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use sha2::Digest;
        let n = self.inner.read(buf)?;
        self.sha.update(&buf[..n]);
        Ok(n)
    }
}

/// Parses a list file into `p` and returns the SHA-256 of the whole file (the rest after the
/// parsed part is read too).
fn parse_file(kind: Kind, format: Format, path: &Path, p: &mut Sink<'_>) -> Result<[u8; 32]> {
    use sha2::Digest;
    let mut r = Hashing {
        inner: std::fs::File::open(path)?,
        sha: sha2::Sha256::new(),
    };
    parse_any_into(kind, format, &mut r, p)?;
    std::io::copy(&mut r, &mut std::io::sink())?;
    Ok(r.sha.finalize().into())
}

/// Reads a list from a file. `format = None`: detect from the content. NSRL is not
/// read in (only path, size and – up to 2 GiB – SHA-256 of the file). The entries are only
/// counted and checked here; they are stored with [`Notes::set_entries_from`].
pub fn read_list_file(kind: Kind, format: Option<Format>, path: &Path) -> Result<ListSource> {
    let meta = std::fs::metadata(path)
        .map_err(|e| CaseError::Other(format!("File {} not readable: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(CaseError::Other(format!(
            "{} is not a file",
            path.display()
        )));
    }
    let mut head = vec![0u8; 4096];
    let n = std::fs::File::open(path)?.read(&mut head)?;
    head.truncate(n);
    let format = match kind {
        Kind::Keyword => Format::Lines,
        _ => format.unwrap_or_else(|| detect_format(&head)),
    };
    let (sha256, summary, input) = if format == Format::Nsrl {
        let sha256 = (meta.len() <= HASH_SOURCE_MAX)
            .then(|| crate::file_sha256(path).ok())
            .flatten();
        (sha256, None, Input::None)
    } else {
        let mut count = |_: Entry| Ok(());
        let mut sink = Sink::new(&mut count);
        let digest = parse_file(kind, format, path, &mut sink)?;
        let sha256 = (meta.len() <= HASH_SOURCE_MAX).then(|| flown6_catalog::hex(&digest));
        (
            sha256,
            Some(sink.summary()),
            Input::File(path.to_path_buf(), digest),
        )
    };
    Ok(ListSource {
        format,
        summary,
        path: Some(path.display().to_string()),
        sha256,
        size: Some(meta.len()),
        kind,
        input,
    })
}

/// Reads a pasted list. NSRL only as a file.
pub fn read_list_text(kind: Kind, format: Option<Format>, raw: &str) -> Result<ListSource> {
    let format = match kind {
        Kind::Keyword => Format::Lines,
        _ => format.unwrap_or_else(|| detect_format(raw.as_bytes())),
    };
    if format == Format::Nsrl {
        return Err(CaseError::Other(
            "Please provide NSRL lists as a file (path)".into(),
        ));
    }
    let mut count = |_: Entry| Ok(());
    let mut sink = Sink::new(&mut count);
    parse_any_into(kind, format, raw.as_bytes(), &mut sink)?;
    // Fingerprint of the pasted text (UTF-8 as received): what was matched can be shown later.
    use sha2::Digest;
    let digest: [u8; 32] = sha2::Sha256::digest(raw.as_bytes()).into();
    Ok(ListSource {
        format,
        summary: Some(sink.summary()),
        path: None,
        sha256: Some(flown6_catalog::hex(&digest)),
        size: Some(raw.len() as u64),
        kind,
        input: Input::Text(raw.to_string()),
    })
}

/// Creates a list from a source and stores its entries. Returns the list.
pub fn create_from_source(
    n: &Notes,
    name: &str,
    kind: Kind,
    policy: Policy,
    src: &ListSource,
    author: &str,
) -> Result<ListInfo> {
    let l = n.create_list(
        &NewList {
            name,
            kind,
            policy,
            format: src.format,
            source: src.path.as_deref(),
            source_sha256: src.sha256.as_deref(),
            source_size: src.size,
        },
        author,
    )?;
    if src.summary.is_some() {
        n.set_entries_from(l.id, src)?;
    }
    Ok(n.list(l.id)?.unwrap_or(l))
}

// ------------------------------------------------------------------ Matching

/// A hash value of a case file in binary form (map key of [`CaseHashes`]): a third of the
/// memory of hex text, and list values are compared without allocating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum HashKey {
    Md5([u8; 16]),
    Sha1([u8; 20]),
    Sha256([u8; 32]),
}

impl HashKey {
    /// Hex text (either case) → key; `None` if not 32, 40 or 64 hex digits.
    fn parse(hex: &[u8]) -> Option<HashKey> {
        match hex.len() {
            32 => unhex(hex).map(HashKey::Md5),
            40 => unhex(hex).map(HashKey::Sha1),
            64 => unhex(hex).map(HashKey::Sha256),
            _ => None,
        }
    }

    fn algo(&self) -> &'static str {
        match self {
            HashKey::Md5(_) => "md5",
            HashKey::Sha1(_) => "sha1",
            HashKey::Sha256(_) => "sha256",
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            HashKey::Md5(b) => b,
            HashKey::Sha1(b) => b,
            HashKey::Sha256(b) => b,
        }
    }
}

fn unhex<const N: usize>(hex: &[u8]) -> Option<[u8; N]> {
    /// Hex digit → value; 0xFF = not a hex digit.
    const NIBBLE: [u8; 256] = {
        let mut t = [0xFFu8; 256];
        let mut i = 0;
        while i < 10 {
            t[b'0' as usize + i] = i as u8;
            i += 1;
        }
        let mut i = 0;
        while i < 6 {
            t[b'a' as usize + i] = 10 + i as u8;
            t[b'A' as usize + i] = 10 + i as u8;
            i += 1;
        }
        t
    };
    if hex.len() != 2 * N {
        return None;
    }
    let mut out = [0u8; N];
    let mut bad = 0u8;
    for (o, &[h, l]) in out.iter_mut().zip(hex.as_chunks::<2>().0) {
        let (hi, lo) = (NIBBLE[usize::from(h)], NIBBLE[usize::from(l)]);
        bad |= hi | lo;
        *o = (hi << 4) | (lo & 0x0F);
    }
    // Valid digits are < 16; one invalid digit sets the high bits.
    (bad < 16).then_some(out)
}

/// Hashes of all files and media of the case file: value → SHA-256 of the file.
///
/// Compact: a case index with 12.5 M source files would need about 9 GB as a map of strings
/// (three keys per file, each with its own copy of the SHA-256); as sorted binary arrays it
/// needs about 76 bytes per file. Lookups are binary searches. Values that are not hex of an
/// MD5, SHA-1 or SHA-256 length are not kept (they cannot match a hash list entry).
#[derive(Default)]
pub struct CaseHashes {
    /// SHA-256 of every file and medium, sorted, once.
    sha256: Vec<[u8; 32]>,
    /// MD5 → position in `sha256`, sorted.
    md5: Vec<([u8; 16], u32)>,
    /// SHA-1 → position in `sha256`, sorted.
    sha1: Vec<([u8; 20], u32)>,
    /// Number of distinct files (by SHA-256).
    pub files: usize,
}

fn to_hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(char::from(H[usize::from(x >> 4)]));
        s.push(char::from(H[usize::from(x & 15)]));
    }
    s
}

const CASE_HASH_SQL: [&str; 2] = [
    "SELECT sha256, md5, sha1 FROM media",
    "SELECT sha256, md5, sha1 FROM source_files",
];

/// Positions of `key` in a sorted array of (value, position).
fn key_range<const N: usize>(v: &[([u8; N], u32)], key: &[u8; N]) -> std::ops::Range<usize> {
    v.partition_point(|(k, _)| k < key)..v.partition_point(|(k, _)| k <= key)
}

impl CaseHashes {
    /// Reads the hashes in two passes over the (narrow) tables: first the SHA-256 values, then MD5
    /// and SHA-1 with the position of their file, so that no intermediate copy of all rows is held.
    pub fn load(case: &Connection) -> Result<CaseHashes> {
        let mut h = CaseHashes::default();
        for sql in CASE_HASH_SQL {
            let mut st = case.prepare(sql)?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                if let rusqlite::types::ValueRef::Text(v) = r.get_ref(0)?
                    && let Some(HashKey::Sha256(b)) = HashKey::parse(v.trim_ascii())
                {
                    h.sha256.push(b);
                }
            }
        }
        h.sha256.sort_unstable();
        h.sha256.dedup();
        h.sha256.shrink_to_fit();
        // Positions are u32: more than 4 billion files do not occur.
        if u32::try_from(h.sha256.len()).is_err() {
            h.sha256.truncate(u32::MAX as usize);
        }
        h.files = h.sha256.len();
        // Per file: MD5 / SHA-1 already taken.
        let mut seen = vec![[false; 2]; h.sha256.len()];
        let (mut md5, mut sha1) = (vec![], vec![]);
        for sql in CASE_HASH_SQL {
            let mut st = case.prepare(sql)?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let rusqlite::types::ValueRef::Text(v) = r.get_ref(0)? else {
                    continue;
                };
                let Some(i) = (match HashKey::parse(v.trim_ascii()) {
                    Some(HashKey::Sha256(b)) => h.sha256.binary_search(&b).ok(),
                    _ => None,
                }) else {
                    continue;
                };
                // Per algorithm the first row of a file that has the value counts (a medium before
                // its source file): a row without MD5 or SHA-1 must not hide one that has it.
                for col in [1, 2] {
                    if let rusqlite::types::ValueRef::Text(v) = r.get_ref(col)? {
                        match HashKey::parse(v.trim_ascii()) {
                            Some(HashKey::Md5(b)) if !std::mem::replace(&mut seen[i][0], true) => {
                                md5.push((b, i as u32));
                            }
                            Some(HashKey::Sha1(b)) if !std::mem::replace(&mut seen[i][1], true) => {
                                sha1.push((b, i as u32));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        md5.sort_unstable();
        sha1.sort_unstable();
        md5.shrink_to_fit();
        sha1.shrink_to_fit();
        h.md5 = md5;
        h.sha1 = sha1;
        Ok(h)
    }

    /// Adds a value of a file with SHA-256 `sha` (tests, small sets; [`CaseHashes::load`]
    /// builds the arrays in one go).
    #[cfg(test)]
    fn add(&mut self, value: &str, sha: &str) {
        let Some(HashKey::Sha256(file)) = HashKey::parse(sha.as_bytes()) else {
            return;
        };
        let Some(key) = HashKey::parse(value.as_bytes()) else {
            return;
        };
        // Positions shift on insert: remap the other arrays.
        let i = match self.sha256.binary_search(&file) {
            Ok(i) => i,
            Err(i) => {
                self.sha256.insert(i, file);
                self.files += 1;
                for (_, p) in self.md5.iter_mut() {
                    if *p as usize >= i {
                        *p += 1;
                    }
                }
                for (_, p) in self.sha1.iter_mut() {
                    if *p as usize >= i {
                        *p += 1;
                    }
                }
                i
            }
        } as u32;
        match key {
            HashKey::Md5(b) => {
                self.md5.push((b, i));
                self.md5.sort_unstable();
                self.md5.dedup();
            }
            HashKey::Sha1(b) => {
                self.sha1.push((b, i));
                self.sha1.sort_unstable();
                self.sha1.dedup();
            }
            HashKey::Sha256(_) => {}
        }
    }

    /// SHA-256 (lower-case hex) of the files with hash value `key`, in a fixed order.
    fn get_key(&self, key: &HashKey) -> impl Iterator<Item = String> + '_ {
        let positions: Box<dyn Iterator<Item = u32> + '_> = match key {
            HashKey::Sha256(b) => Box::new(
                self.sha256
                    .binary_search(b)
                    .ok()
                    .map(|i| i as u32)
                    .into_iter(),
            ),
            HashKey::Md5(b) => Box::new(self.md5[key_range(&self.md5, b)].iter().map(|e| e.1)),
            HashKey::Sha1(b) => Box::new(self.sha1[key_range(&self.sha1, b)].iter().map(|e| e.1)),
        };
        positions.filter_map(|i| self.sha256.get(i as usize).map(|s| to_hex(s)))
    }

    /// Whether any file has hash value `key`.
    fn contains(&self, key: &HashKey) -> bool {
        match key {
            HashKey::Sha256(b) => self.sha256.binary_search(b).is_ok(),
            HashKey::Md5(b) => !key_range(&self.md5, b).is_empty(),
            HashKey::Sha1(b) => !key_range(&self.sha1, b).is_empty(),
        }
    }

    /// Every distinct hash value of the case, sorted by algorithm and value.
    fn keys(&self) -> impl Iterator<Item = HashKey> + '_ {
        let mut md5 = self.md5.iter().map(|e| e.0).peekable();
        let md5 = std::iter::from_fn(move || {
            let k = md5.next()?;
            while md5.peek() == Some(&k) {
                md5.next();
            }
            Some(HashKey::Md5(k))
        });
        let mut sha1 = self.sha1.iter().map(|e| e.0).peekable();
        let sha1 = std::iter::from_fn(move || {
            let k = sha1.next()?;
            while sha1.peek() == Some(&k) {
                sha1.next();
            }
            Some(HashKey::Sha1(k))
        });
        md5.chain(sha1)
            .chain(self.sha256.iter().map(|b| HashKey::Sha256(*b)))
    }

    /// SHA-256 of the files with hash value `value` (hex, either case).
    pub fn get(&self, value: &str) -> Vec<String> {
        match HashKey::parse(value.trim().as_bytes()) {
            Some(k) => self.get_key(&k).collect(),
            None => Vec::new(),
        }
    }

    /// Whether any file has hash value `hex` (hex, either case); no allocation.
    fn contains_hex(&self, hex: &[u8]) -> Option<HashKey> {
        HashKey::parse(hex).filter(|k| self.contains(k))
    }
}

/// A hit of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub sha256: String,
    pub algo: String,
    pub value: String,
    pub category: Option<String>,
    pub label: Option<String>,
    pub distance: Option<u32>,
}

/// A hit of a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordHit {
    pub record_key: String,
    pub value: String,
    pub category: Option<String>,
    pub distance: Option<u32>,
}

/// Matching of read-in hash entries against the files of the case.
pub fn match_entries(hashes: &CaseHashes, entries: &[Entry]) -> Vec<FileHit> {
    let mut out = vec![];
    for e in entries {
        match_entry(hashes, e, &mut out);
    }
    dedup_file_hits(out)
}

/// Hits of one list entry (appended to `out`, not yet deduplicated).
fn match_entry(hashes: &CaseHashes, e: &Entry, out: &mut Vec<FileHit>) {
    let Some(key) = HashKey::parse(e.value.as_bytes()) else {
        return;
    };
    for sha in hashes.get_key(&key) {
        out.push(FileHit {
            sha256: sha.to_string(),
            algo: e.algo.clone(),
            value: e.value.clone(),
            category: e.category.clone(),
            label: e.label.clone(),
            distance: None,
        });
    }
}

/// Matches the stored entries of a hash list while reading them (in list order); only the
/// entries with a hit are materialized. Returns the number of entries read.
fn match_stored_entries(
    n: &Notes,
    id: i64,
    hashes: &CaseHashes,
    out: &mut Vec<FileHit>,
) -> Result<usize> {
    let mut st = n.conn().prepare(
        "SELECT algo, value, category, label FROM list_entries WHERE list_id = ?1 ORDER BY rowid",
    )?;
    let mut rows = st.query([id])?;
    let mut read = 0;
    while let Some(r) = rows.next()? {
        read += 1;
        let rusqlite::types::ValueRef::Text(v) = r.get_ref(1)? else {
            continue;
        };
        if HashKey::parse(v).is_some_and(|k| hashes.contains(&k)) {
            let e = Entry {
                algo: r.get(0)?,
                value: r.get(1)?,
                category: r.get(2)?,
                label: r.get(3)?,
            };
            match_entry(hashes, &e, out);
        }
    }
    Ok(read)
}

fn dedup_file_hits(mut v: Vec<FileHit>) -> Vec<FileHit> {
    v.sort_by(|a, b| (&a.sha256, &a.value).cmp(&(&b.sha256, &b.value)));
    v.dedup_by(|a, b| a.sha256 == b.sha256 && a.value == b.value);
    v
}

/// Progress of a long match: entries read; returning `true` = cancel.
pub type Progress<'a> = &'a dyn Fn(u64) -> bool;

/// Reads an NSRL file and matches every line. RDS 3 is SQLite (table `FILE` with `sha256`,
/// `sha1`, `md5`, `file_name`), older RDS are CSV (`"SHA-1","MD5","CRC32","FileName",…`).
/// Returns hits and number of entries read.
///
/// Hundreds of millions of rows: per row nothing is allocated; values are compared in binary
/// form and the label (file name) is only read for a hit. If the RDS database has an index on
/// every hash column, the case hashes are looked up there instead of reading the whole table.
pub fn match_nsrl(
    path: &Path,
    hashes: &CaseHashes,
    progress: Progress,
) -> Result<(Vec<FileHit>, u64)> {
    let mut head = [0u8; 16];
    let n = std::fs::File::open(path)?.read(&mut head)?;
    let mut out = vec![];
    let mut count = 0u64;
    let category = Some("NSRL".to_string());
    // `raw`: the value as in the file (quotes and blanks are removed here).
    let hit =
        |algo: &str, key: HashKey, raw: &str, label: Option<String>, out: &mut Vec<FileHit>| {
            let v = raw.trim().trim_matches('"').trim().to_ascii_lowercase();
            for sha in hashes.get_key(&key) {
                out.push(FileHit {
                    sha256: sha.to_string(),
                    algo: algo.into(),
                    value: v.clone(),
                    category: category.clone(),
                    label: label.clone(),
                    distance: None,
                });
            }
        };
    let key_of = |raw: &[u8]| {
        std::str::from_utf8(raw)
            .ok()
            .and_then(|s| hashes.contains_hex(s.trim().trim_matches('"').trim().as_bytes()))
    };
    if head[..n].starts_with(b"SQLite format 3\0") {
        // Not a case file: not via `open_read_only` (that requires `meta.schema_version`).
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")?;
        let cols: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('FILE')")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let has = |c: &str| cols.iter().any(|x| x.eq_ignore_ascii_case(c));
        if cols.is_empty() {
            return Err(CaseError::Other(
                "NSRL database without table FILE (expected: RDS from version 3)".into(),
            ));
        }
        let algos: Vec<&str> = ["sha256", "sha1", "md5"]
            .into_iter()
            .filter(|a| has(a))
            .collect();
        if algos.is_empty() {
            return Err(CaseError::Other(
                "NSRL database: table FILE without a column sha256, sha1 or md5".into(),
            ));
        }
        let name = if has("file_name") {
            "file_name"
        } else {
            "NULL"
        };
        if let Some(lookups) = nsrl_lookups(&conn, &algos, name)? {
            // Index path: per case value one index lookup (upper and lower case; RDS stores
            // upper case). The rows of a value are taken in table order, as when reading the table.
            count = conn.query_row("SELECT count(*) FROM FILE", [], |r| r.get::<_, i64>(0))? as u64;
            if progress(count) {
                return Err(CaseError::Other("cancelled".into()));
            }
            // Sorted by algorithm and value ([`CaseHashes::keys`]).
            let keys = hashes.keys();
            let mut lookup: Vec<(&str, rusqlite::CachedStatement<'_>)> = vec![];
            for (algo, sql) in &lookups {
                lookup.push((algo, conn.prepare_cached(sql)?));
            }
            let mut rows: Vec<(i64, Option<String>, String)> = vec![];
            for (done, key) in keys.into_iter().enumerate() {
                if done % 100_000 == 99_999 && progress(count) {
                    return Err(CaseError::Other("cancelled".into()));
                }
                let Some((algo, st)) = lookup.iter_mut().find(|l| l.0 == key.algo()) else {
                    continue;
                };
                let algo: &str = algo;
                let lower: String = key.bytes().iter().map(|b| format!("{b:02x}")).collect();
                let upper = lower.to_ascii_uppercase();
                rows.clear();
                let mut q = st.query(params![upper, lower])?;
                while let Some(r) = q.next()? {
                    if let rusqlite::types::ValueRef::Text(v) = r.get_ref(2)? {
                        rows.push((
                            r.get(0)?,
                            r.get::<_, Option<String>>(1).ok().flatten(),
                            String::from_utf8_lossy(v).into_owned(),
                        ));
                    }
                }
                rows.sort_by_key(|r| r.0);
                for (_, label, raw) in rows.drain(..) {
                    hit(algo, key, &raw, label, &mut out);
                }
            }
            return Ok((dedup_file_hits(out), count));
        }
        let sql = format!("SELECT {name}, {} FROM FILE", algos.join(", "));
        let mut st = conn.prepare(&sql)?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            count += 1;
            if count.is_multiple_of(1_000_000) && progress(count) {
                return Err(CaseError::Other("cancelled".into()));
            }
            for (i, a) in algos.iter().enumerate() {
                let rusqlite::types::ValueRef::Text(v) = r.get_ref(i + 1)? else {
                    continue;
                };
                if let Some(key) = key_of(v) {
                    let label: Option<String> = r.get(0).ok().flatten();
                    hit(a, key, &String::from_utf8_lossy(v), label, &mut out);
                }
            }
        }
    } else {
        let mut r = BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
        let mut line = Vec::new();
        if !read_line(&mut r, &mut line)? {
            return Ok((out, 0));
        }
        let header = split_csv(lossy(&line).trim_start_matches('\u{feff}'));
        let idx: Vec<(usize, &str)> = header
            .iter()
            .enumerate()
            .filter_map(|(i, c)| hash_column(c).filter(|a| *a != "pdq").map(|a| (i, a)))
            .collect();
        if idx.is_empty() {
            return Err(CaseError::Other(
                "NSRL file without a column SHA-1/MD5/SHA-256 in the header row".into(),
            ));
        }
        let last = idx.iter().map(|(i, _)| *i).max().unwrap_or(0);
        let name = header.iter().position(|c| label_column(c));
        let mut fields: Vec<(usize, usize)> = Vec::new();
        while read_line(&mut r, &mut line)? {
            count += 1;
            if count.is_multiple_of(1_000_000) && progress(count) {
                return Err(CaseError::Other("cancelled".into()));
            }
            csv_fields(&line, last, &mut fields);
            for (i, a) in &idx {
                let Some(&(s, e)) = fields.get(*i) else {
                    continue;
                };
                if let Some(key) = key_of(&line[s..e]) {
                    // Hit (rare): the whole line as before, for the label.
                    let text = lossy(&line);
                    let cols = split_csv(&text);
                    let label = name.and_then(|i| opt(cols.get(i).map(String::as_str)));
                    let raw = cols.get(*i).map(String::as_str).unwrap_or_default();
                    hit(a, key, raw, label, &mut out);
                }
            }
        }
    }
    Ok((dedup_file_hits(out), count))
}

/// Index lookups for an RDS database: per hash column a query by value, if SQLite would answer
/// it via an index (checked with the query plan, so a missing or unusable index never turns
/// into one full table scan per case value). `None`: read the whole table.
fn nsrl_lookups(
    conn: &Connection,
    algos: &[&'static str],
    name: &str,
) -> Result<Option<Vec<(&'static str, String)>>> {
    let mut out = vec![];
    for a in algos {
        // `rowid`: table order of the rows of a value (fails for a table without rowid).
        let sql = format!("SELECT rowid, {name}, {a} FROM FILE WHERE {a} IN (?1, ?2)");
        let Ok(mut st) = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")) else {
            return Ok(None);
        };
        let plan: Vec<String> = st
            .query_map(params!["", ""], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        if !plan
            .iter()
            .any(|p| p.starts_with("SEARCH") && p.contains("INDEX"))
        {
            return Ok(None);
        }
        out.push((*a, sql));
    }
    Ok(Some(out))
}

/// Reads one line (without `\n` / `\r\n`) into `buf`; `false` at the end.
fn read_line(r: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<bool> {
    buf.clear();
    if r.read_until(b'\n', buf)? == 0 {
        return Ok(false);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    Ok(true)
}

/// Line as text; invalid UTF-8 replaced by U+FFFD (as in `lossy_lines`).
fn lossy(line: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(line)
}

/// Byte ranges of the fields `0..=last` of a CSV line, split like [`split_csv`] (separator
/// `;` if more frequent than `,`; separators inside quotes do not count), without unquoting.
/// Separator and quote are ASCII and never part of a multi-byte UTF-8 sequence.
fn csv_fields(line: &[u8], last: usize, out: &mut Vec<(usize, usize)>) {
    out.clear();
    let semi = line.iter().filter(|&&b| b == b';').count();
    let comma = line.iter().filter(|&&b| b == b',').count();
    let sep = if semi > comma { b';' } else { b',' };
    let mut quoted = false;
    let mut start = 0;
    for (i, &b) in line.iter().enumerate() {
        // An escaped quote (`""`) toggles twice: the same state as `split_csv`.
        if b == b'"' {
            quoted = !quoted;
        } else if b == sep && !quoted {
            out.push((start, i));
            if out.len() > last {
                return;
            }
            start = i + 1;
        }
    }
    out.push((start, line.len()));
}

/// Records for file hits: records with a matched medium and records of the
/// file system (`<platform>/filesystem/…`) whose source file is matched.
pub fn records_for_files(case: &Connection, hits: &[FileHit]) -> Result<Vec<RecordHit>> {
    let mut by_sha: HashMap<&str, Vec<&FileHit>> = HashMap::new();
    for h in hits {
        by_sha.entry(h.sha256.as_str()).or_default().push(h);
    }
    let mut out = vec![];
    if by_sha.is_empty() {
        return Ok(out);
    }
    let mut add = |key: String, sha: &str| {
        if let Some(list) = by_sha.get(sha) {
            for h in list {
                out.push(RecordHit {
                    record_key: key.clone(),
                    value: h.value.clone(),
                    category: h.category.clone(),
                    distance: h.distance,
                });
            }
        }
    };
    {
        // Records with a matched medium: per hit via the index on `artifact_media.media_sha256`
        // (values are stored in lower case), instead of reading every media reference of the case.
        let mut st = case.prepare(
            "SELECT a.record_key FROM artifact_media m JOIN artifacts a ON a.id = m.artifact_id \
             WHERE m.media_sha256 = ?1 AND a.record_key IS NOT NULL",
        )?;
        let shas: Vec<&str> = by_sha.keys().copied().collect();
        for sha in shas {
            let keys = st
                .query_map([sha], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for key in keys {
                add(key, sha);
            }
        }
    }
    // Records of the file system descriptions whose source file is matched. The descriptions
    // come from a small table (a `LIKE '%…'` over `artifacts` would walk the whole index on
    // `description_id`): with records from the counters (schema 5), otherwise all embedded ones.
    let descs_sql = if has_table(case, "description_stats")? {
        "SELECT description_id FROM description_stats \
         WHERE n > 0 AND description_id LIKE '%/filesystem/%' ORDER BY 1"
    } else {
        "SELECT id FROM descriptions WHERE id LIKE '%/filesystem/%' ORDER BY 1"
    };
    let descs: Vec<String> = case
        .prepare(descs_sql)?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if descs.is_empty() {
        // Nothing to look up.
    } else if has_table(case, "segments")? {
        // Matched source files from the narrow table `source_files`, then their records via the
        // ID ranges in `segments` (description, source file) and the primary key: the wide rows
        // of millions of file system records are never read.
        let mut matched: Vec<(i64, String)> = vec![];
        {
            let mut st = case.prepare("SELECT id, sha256 FROM source_files")?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let (Ok(id), Ok(Some(sha))) = (r.get::<_, i64>(0), r.get::<_, Option<String>>(1))
                else {
                    continue;
                };
                let sha = sha.to_ascii_lowercase();
                if by_sha.contains_key(sha.as_str()) {
                    matched.push((id, sha));
                }
            }
        }
        let mut seg = case.prepare(
            "SELECT min_id, max_id FROM segments WHERE description_id = ?1 AND source_file_id = ?2",
        )?;
        let mut keys = case.prepare(
            // `+`: via the primary key range, not via the index on `description_id` (which
            // would visit every record of the description).
            "SELECT record_key FROM artifacts WHERE id BETWEEN ?1 AND ?2 \
             AND +source_file_id = ?3 AND +description_id = ?4 AND record_key IS NOT NULL",
        )?;
        for (sf, sha) in &matched {
            for d in &descs {
                let Some((lo, hi)) = seg
                    .query_row(params![d, sf], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                    })
                    .optional()?
                else {
                    continue;
                };
                let found = keys
                    .query_map(params![lo, hi, sf, d], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for key in found {
                    add(key, sha);
                }
            }
        }
    } else {
        // Case files without derived structures (before schema 5): per file system description
        // via the index on `description_id`; chats, browsers etc. are never touched.
        let mut st = case.prepare(
            "SELECT a.record_key, s.sha256 FROM artifacts a JOIN source_files s ON s.id = a.source_file_id \
             WHERE a.record_key IS NOT NULL AND a.description_id = ?1",
        )?;
        for d in &descs {
            let mut rows = st.query([d])?;
            while let Some(r) = rows.next()? {
                let key: String = r.get(0)?;
                let sha: String = r.get(1)?;
                add(key, &sha.to_ascii_lowercase());
            }
        }
    }
    out.sort_by(|a, b| (&a.record_key, &a.value).cmp(&(&b.record_key, &b.value)));
    out.dedup_by(|a, b| a.record_key == b.record_key && a.value == b.value);
    Ok(out)
}

/// Does the case file have the table `name`?
fn has_table(case: &Connection, name: &str) -> Result<bool> {
    crate::table_exists(case, "main", name)
}

/// Tokens of the field names of the descriptions in the case (the keys of the records' JSON).
fn record_keys(case: &Connection) -> Result<HashSet<String>> {
    let mut names: Vec<String> = vec![];
    if has_table(case, "descriptions")? {
        let mut st = case.prepare("SELECT yaml FROM descriptions")?;
        for y in st.query_map([], |r| r.get::<_, String>(0))? {
            if let Ok(d) = flown6_catalog::parse_yaml(&y?) {
                names.extend(d.fields.keys().cloned());
            }
        }
    }
    Ok(key_tokens(names.iter().map(String::as_str)))
}

/// Matching of a keyword list: terms via the full-text index (like the viewer's search),
/// regular expressions over the data of every record.
pub fn match_keywords(
    case: &Connection,
    entries: &[Entry],
    progress: Progress,
) -> Result<Vec<RecordHit>> {
    let mut out = vec![];
    for e in entries.iter().filter(|e| e.algo == "term") {
        let Some(q) = fts_query(&e.value) else {
            continue;
        };
        let mut st = case.prepare(
            "SELECT a.record_key FROM artifacts_fts f JOIN artifacts a ON a.id = f.rowid \
             WHERE artifacts_fts MATCH ?1 AND a.record_key IS NOT NULL",
        )?;
        let keys = st.query_map([&q], |r| r.get::<_, String>(0))?;
        let keys = keys.collect::<rusqlite::Result<Vec<String>>>()?;
        // A term that is (the start of) a key name or `null` would hit every record of a kind:
        // such hits count only when the values contain the term (G4).
        let check = needs_values_check(&q, &record_keys(case)?);
        let mut data = case.prepare_cached("SELECT data FROM artifacts WHERE record_key = ?1")?;
        for k in keys {
            if check {
                let d: Option<String> = data.query_row([&k], |r| r.get(0)).optional()?;
                if d.is_some_and(|d| !values_match(&d, &q)) {
                    continue;
                }
            }
            out.push(RecordHit {
                record_key: k,
                value: e.value.clone(),
                category: e.category.clone(),
                distance: None,
            });
        }
    }
    let regexes: Vec<(regex::Regex, &Entry)> = entries
        .iter()
        .filter(|e| e.algo == "regex")
        .filter_map(|e| {
            regex::RegexBuilder::new(&e.value)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .ok()
                .map(|r| (r, e))
        })
        .collect();
    if !regexes.is_empty() {
        let mut st =
            case.prepare("SELECT record_key, data FROM artifacts WHERE record_key IS NOT NULL")?;
        let mut rows = st.query([])?;
        let mut n = 0u64;
        while let Some(r) = rows.next()? {
            n += 1;
            if n.is_multiple_of(100_000) && progress(n) {
                return Err(CaseError::Other("cancelled".into()));
            }
            let data: String = r.get(1)?;
            let text = json_text(&data);
            for (re, e) in &regexes {
                if re.is_match(&text) {
                    out.push(RecordHit {
                        record_key: r.get(0)?,
                        // With the `/…/` marker: a term with the same text is a different hit.
                        value: format!("/{}/", e.value),
                        category: e.category.clone(),
                        distance: None,
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| (&a.record_key, &a.value).cmp(&(&b.record_key, &b.value)));
    out.dedup_by(|a, b| a.record_key == b.record_key && a.value == b.value);
    Ok(out)
}

/// Tokens like the full-text index's `unicode61` tokenizer: runs of letters and digits, lower
/// case, common Latin diacritics removed. Characters it cannot fold are kept as they are.
fn fts_tokens(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            for l in c.to_lowercase() {
                cur.push(fold(l));
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Latin letter without its diacritic (as `remove_diacritics` of the tokenizer).
fn fold(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' | 'ŧ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

/// The phrases of a full-text expression of [`fts_query`] (`"a b"* "c"*`), unescaped.
fn fts_phrases(q: &str) -> Vec<String> {
    let mut out = vec![];
    let mut chars = q.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut p = String::new();
        while let Some(c) = chars.next() {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    p.push('"');
                } else {
                    break;
                }
            } else {
                p.push(c);
            }
        }
        out.push(p);
    }
    out
}

/// Whether a record found by the full-text expression `fts` (of [`fts_query`]) also matches it
/// in its **values** (geo-rel G4): the index covers the raw JSON, so key names (`media_size`)
/// and `null` match every record of a kind. Same rules as the index: each phrase as consecutive
/// tokens, the last one as a prefix, all phrases required. When unsure (text it cannot read as
/// JSON) it says yes: a post-filter must never drop a real hit.
pub fn values_match(data: &str, fts: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
        return true;
    };
    let mut text = String::new();
    walk_values(&v, &mut text);
    let tokens = fts_tokens(&text);
    fts_phrases(fts).iter().all(|p| {
        let q = fts_tokens(p);
        let Some((last, head)) = q.split_last() else {
            return true;
        };
        tokens
            .windows(q.len())
            .any(|w| w[..head.len()] == *head && w[head.len()].starts_with(last.as_str()))
    })
}

/// Whether a full-text expression can match where values do not: one of its tokens is a prefix
/// of a key token (`keys`: tokens of the field names) or of `null`, `true`, `false`. Only then
/// the hits need [`values_match`].
pub fn needs_values_check(fts: &str, keys: &HashSet<String>) -> bool {
    fts_phrases(fts)
        .iter()
        .flat_map(|p| fts_tokens(p))
        .any(|t| {
            ["null", "true", "false"]
                .iter()
                .any(|k| k.starts_with(t.as_str()))
                || keys.iter().any(|k| k.starts_with(t.as_str()))
        })
}

/// [`fts_tokens`] of field names (the keys of the records' JSON).
pub fn key_tokens<'a>(names: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    names.into_iter().flat_map(fts_tokens).collect()
}

fn walk_values(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        serde_json::Value::Number(n) => {
            out.push_str(&n.to_string());
            out.push('\n');
        }
        serde_json::Value::Bool(b) => {
            out.push_str(if *b { "true\n" } else { "false\n" });
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| walk_values(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| walk_values(x, out)),
        serde_json::Value::Null => {}
    }
}

/// The values of a JSON object as text, one line per value (without keys and punctuation), so
/// regular expressions only match contents.
fn json_text(data: &str) -> String {
    fn walk(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => {
                out.push_str(s);
                out.push('\n');
            }
            serde_json::Value::Number(n) => {
                out.push_str(&n.to_string());
                out.push('\n');
            }
            serde_json::Value::Bool(b) => {
                out.push_str(if *b { "true\n" } else { "false\n" });
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            serde_json::Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            serde_json::Value::Null => {}
        }
    }
    match serde_json::from_str::<serde_json::Value>(data) {
        Ok(v) => {
            let mut s = String::new();
            walk(&v, &mut s);
            s
        }
        Err(_) => data.to_string(),
    }
}

/// Search text → FTS5 expression: every word as a phrase with prefix star, AND-joined (like the
/// viewer's search).
pub fn fts_query(q: &str) -> Option<String> {
    // Control characters separate like whitespace (as in the viewer): a NUL byte would otherwise end the
    // expression in the middle of the phrase, and the whole matching of the list would fail.
    let parts: Vec<String> = q
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

// ------------------------------------------------------------------ Sidecar

pub fn list_info(r: &rusqlite::Row) -> rusqlite::Result<ListInfo> {
    Ok(ListInfo {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        policy: r.get(3)?,
        format: r.get(4)?,
        source: r.get(5)?,
        source_sha256: r.get(6)?,
        entries: r.get(7)?,
        rejected: r.get(8)?,
        status: r.get(9)?,
        error: r.get(10)?,
        matched_at: r.get(11)?,
        matched_case: r.get(12)?,
        file_hits: r.get(13)?,
        hits: r.get(14)?,
        author: r.get(15)?,
        created_at: r.get(16)?,
    })
}

pub const LIST_COLS: &str = "id, name, kind, policy, format, source, source_sha256, entries, rejected, \
    status, error, matched_at, matched_case, file_hits, hits, author, created_at";

/// New list: name, kind, effect, format, origin.
pub struct NewList<'a> {
    pub name: &'a str,
    pub kind: Kind,
    pub policy: Policy,
    pub format: Format,
    pub source: Option<&'a str>,
    pub source_sha256: Option<&'a str>,
    pub source_size: Option<u64>,
}

/// Hit of a value with examples (for the "List matching" view).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValueMatch {
    pub value: String,
    pub category: Option<String>,
    pub label: Option<String>,
    pub files: i64,
    pub records: i64,
    pub min_distance: Option<i64>,
}

impl Notes {
    pub fn lists(&self) -> Result<Vec<ListInfo>> {
        let mut st = self
            .conn()
            .prepare(&format!("SELECT {LIST_COLS} FROM lists ORDER BY id"))?;
        let v = st
            .query_map([], list_info)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn list(&self, id: i64) -> Result<Option<ListInfo>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {LIST_COLS} FROM lists WHERE id = ?1"),
                [id],
                list_info,
            )
            .optional()?)
    }

    pub fn create_list(&self, l: &NewList, author: &str) -> Result<ListInfo> {
        let name = l.name.trim();
        if name.is_empty() {
            return Err(CaseError::Other("The list name is missing".into()));
        }
        if l.kind == Kind::Keyword && l.policy != Policy::Alert {
            return Err(CaseError::Other(
                "Keyword lists always have the effect “Highlight”".into(),
            ));
        }
        if l.format == Format::Nsrl && l.kind != Kind::Hash {
            return Err(CaseError::Other("NSRL is a hash list".into()));
        }
        let tx = self.conn().unchecked_transaction()?;
        let id = next_list_id(&tx)?;
        tx.execute(
            "INSERT INTO lists(id, name, kind, policy, format, source, source_sha256, source_size, author, created_at) \
             VALUES (?10, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                name,
                l.kind.as_str(),
                l.policy.as_str(),
                l.format.as_str(),
                l.source,
                l.source_sha256,
                l.source_size.map(|s| s as i64),
                author,
                crate::notes::now_ms(),
                id
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('lists_last_id', ?1)",
            [id.to_string()],
        )?;
        tx.commit()?;
        self.log(
            author,
            "list.create",
            Some(&format!("list:{id}")),
            Some(&format!(
                "{name} · {} · {} · {}",
                l.kind.as_str(),
                l.policy.as_str(),
                l.source_sha256
                    .map(|s| format!("SHA-256 {s}"))
                    .unwrap_or_else(|| l.source.unwrap_or("pasted").to_string())
            )),
        )?;
        self.list(id)?
            .ok_or_else(|| CaseError::Other("List not created".into()))
    }

    pub fn rename_list(&self, id: i64, name: &str, policy: Option<Policy>) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(CaseError::Other("The list name is missing".into()));
        }
        if let Some(p) = policy {
            let kind: Option<String> = self
                .conn()
                .query_row("SELECT kind FROM lists WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            if kind.as_deref() == Some("keyword") && p != Policy::Alert {
                return Err(CaseError::Other(
                    "Keyword lists always have the effect “Highlight”".into(),
                ));
            }
            self.conn().execute(
                "UPDATE lists SET name = ?2, policy = ?3 WHERE id = ?1",
                params![id, name, p.as_str()],
            )?;
        } else {
            self.conn().execute(
                "UPDATE lists SET name = ?2 WHERE id = ?1",
                params![id, name],
            )?;
        }
        Ok(())
    }

    /// [`Notes::delete_list_as`] under the name of the system user (command line).
    pub fn delete_list(&self, id: i64) -> Result<()> {
        let author = ["USER", "USERNAME"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .find(|a| !a.trim().is_empty())
            .unwrap_or_else(|| "Examiner".into());
        self.delete_list_as(id, &author)
    }

    /// Deletes a list with its entries and hits. Name, kind and source stay in the activity log
    /// (`list.delete`), written in the same transaction: no list disappears without a trace. A list
    /// that does not exist changes nothing and logs nothing.
    pub fn delete_list_as(&self, id: i64, author: &str) -> Result<()> {
        let Some(l) = self.list(id)? else {
            return Ok(());
        };
        let source = l.source_sha256.or(l.source).unwrap_or_default();
        let tx = self.conn().unchecked_transaction()?;
        self.log(
            author,
            "list.delete",
            Some(&format!("list:{id}")),
            Some(&format!("{} · {} · {source}", l.name, l.kind)),
        )?;
        for t in ["list_hits", "list_file_hits", "list_entries"] {
            tx.execute(&format!("DELETE FROM {t} WHERE list_id = ?1"), [id])?;
        }
        tx.execute("DELETE FROM lists WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Replaces the entries of a list. Hits then count as stale.
    pub fn set_entries(&self, id: i64, parsed: &Parsed) -> Result<()> {
        self.replace_entries(id, &mut |emit| {
            for e in &parsed.entries {
                emit(e.clone())?;
            }
            Ok(parsed.rejected)
        })
    }

    /// Replaces the entries of a list with those of `src`, reading the source again and
    /// inserting while reading (one transaction; memory stays small for any list size). A source
    /// file whose content changed since [`read_list_file`] is refused and nothing is changed.
    /// NSRL (nothing read in) leaves the list without entries.
    pub fn set_entries_from(&self, id: i64, src: &ListSource) -> Result<()> {
        self.replace_entries(id, &mut |emit| {
            let mut sink = Sink::new(emit);
            match &src.input {
                Input::None => {}
                Input::Text(raw) => {
                    parse_any_into(src.kind, src.format, raw.as_bytes(), &mut sink)?;
                }
                Input::File(path, digest) => {
                    let now = parse_file(src.kind, src.format, path, &mut sink)?;
                    if now != *digest {
                        return Err(CaseError::Other(format!(
                            "The file {} changed while it was read in; please import it again",
                            path.display()
                        )));
                    }
                }
            }
            Ok(sink.rejected)
        })
    }

    /// Deletes the entries of list `id`, inserts what `fill` emits and sets the counts, all in
    /// one transaction. `fill` returns the number of rejected lines.
    fn replace_entries(
        &self,
        id: i64,
        fill: &mut dyn FnMut(Emit<'_>) -> Result<usize>,
    ) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        tx.execute("DELETE FROM list_entries WHERE list_id = ?1", [id])?;
        let mut count = 0usize;
        let rejected = {
            let mut st = tx.prepare(
                "INSERT INTO list_entries(list_id, algo, value, category, label) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            let mut emit = |e: Entry| -> Result<()> {
                st.execute(params![id, e.algo, e.value, e.category, e.label])?;
                count += 1;
                Ok(())
            };
            fill(&mut emit)?
        };
        tx.execute(
            "UPDATE lists SET entries = ?2, rejected = ?3, status = 'stale' WHERE id = ?1",
            params![id, count as i64, rejected as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// New origin of a list (when replacing the entries).
    pub fn set_list_source(
        &self,
        id: i64,
        source: Option<&str>,
        sha256: Option<&str>,
        size: Option<u64>,
        format: Format,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE lists SET source = ?2, source_sha256 = ?3, source_size = ?4, format = ?5 WHERE id = ?1",
            params![id, source, sha256, size.map(|s| s as i64), format.as_str()],
        )?;
        Ok(())
    }

    pub fn entries(&self, id: i64) -> Result<Vec<Entry>> {
        let mut st = self.conn().prepare(
            "SELECT algo, value, category, label FROM list_entries WHERE list_id = ?1 ORDER BY rowid",
        )?;
        let v = st
            .query_map([id], |r| {
                Ok(Entry {
                    algo: r.get(0)?,
                    value: r.get(1)?,
                    category: r.get(2)?,
                    label: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn set_list_status(&self, id: i64, status: &str, error: Option<&str>) -> Result<()> {
        self.conn().execute(
            "UPDATE lists SET status = ?2, error = ?3 WHERE id = ?1",
            params![id, status, error],
        )?;
        Ok(())
    }

    /// Revision of the hits of some lists (`ids`) or of all lists with a policy: a text that
    /// changes with every match, deletion (also of a list whose ID is taken again) and policy
    /// change, and the number of record hits. The viewer keeps ID sets of large list filters
    /// per revision (geo-rel G10).
    pub fn lists_revision(&self, ids: &[i64], policy: Option<&str>) -> Result<(String, i64)> {
        let (w, values): (String, Vec<rusqlite::types::Value>) = match policy {
            Some(p) => ("policy = ?".into(), vec![p.to_string().into()]),
            None => (
                format!("id IN ({})", vec!["?"; ids.len()].join(",")),
                ids.iter().map(|i| (*i).into()).collect(),
            ),
        };
        if policy.is_none() && ids.is_empty() {
            return Ok((String::new(), 0));
        }
        Ok(self.conn().query_row(
            &format!(
                "SELECT coalesce(group_concat(x, ','), ''), coalesce(sum(h), 0) FROM \
                 (SELECT id || ':' || status || ':' || coalesce(matched_at, '') || ':' || hits || ':' || policy || ':' || created_at AS x, \
                  hits AS h FROM lists WHERE {w} ORDER BY id)"
            ),
            rusqlite::params_from_iter(values.iter()),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// Stores the result of a match (replaces earlier hits).
    pub fn store_hits(
        &self,
        id: i64,
        files: &[FileHit],
        records: &[RecordHit],
        scanned: Option<u64>,
        case_sha256: Option<&str>,
    ) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        tx.execute("DELETE FROM list_file_hits WHERE list_id = ?1", [id])?;
        tx.execute("DELETE FROM list_hits WHERE list_id = ?1", [id])?;
        {
            let mut st = tx.prepare(
                "INSERT INTO list_file_hits(list_id, sha256, algo, value, category, label, distance) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for h in files {
                st.execute(params![
                    id, h.sha256, h.algo, h.value, h.category, h.label, h.distance
                ])?;
            }
            let mut st = tx.prepare(
                "INSERT INTO list_hits(list_id, record_key, value, category, distance) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for h in records {
                st.execute(params![id, h.record_key, h.value, h.category, h.distance])?;
            }
        }
        let distinct_records: HashSet<&str> =
            records.iter().map(|h| h.record_key.as_str()).collect();
        let distinct_files: HashSet<&str> = files.iter().map(|h| h.sha256.as_str()).collect();
        tx.execute(
            "UPDATE lists SET status = 'ready', error = NULL, matched_at = ?2, matched_case = ?3, \
             file_hits = ?4, hits = ?5, entries = CASE WHEN ?6 IS NULL THEN entries ELSE ?6 END WHERE id = ?1",
            params![
                id,
                crate::notes::now_ms(),
                case_sha256,
                distinct_files.len() as i64,
                distinct_records.len() as i64,
                scanned.map(|n| n as i64)
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Values with hits, by number of records descending; at most `limit`.
    pub fn value_matches(&self, id: i64, limit: usize) -> Result<(Vec<ValueMatch>, bool)> {
        let mut st = self.conn().prepare(
            "SELECT v.value, max(v.category), max(v.label), sum(v.files), sum(v.records), min(v.distance) FROM ( \
               SELECT value, category, label, count(DISTINCT sha256) AS files, 0 AS records, min(distance) AS distance \
                 FROM list_file_hits WHERE list_id = ?1 GROUP BY value \
               UNION ALL \
               SELECT value, category, NULL, 0, count(DISTINCT record_key), min(distance) \
                 FROM list_hits WHERE list_id = ?1 GROUP BY value \
             ) v GROUP BY v.value ORDER BY sum(v.records) DESC, sum(v.files) DESC, v.value LIMIT ?2",
        )?;
        let mut v: Vec<ValueMatch> = st
            .query_map(params![id, (limit + 1) as i64], |r| {
                Ok(ValueMatch {
                    value: r.get(0)?,
                    category: r.get(1)?,
                    label: r.get(2)?,
                    files: r.get(3)?,
                    records: r.get(4)?,
                    min_distance: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let more = v.len() > limit;
        v.truncate(limit);
        Ok((v, more))
    }

    /// SHA-256 of all files that a list with effect `block` matches.
    pub fn blocked_files(&self) -> Result<HashSet<String>> {
        let mut st = self.conn().prepare(
            "SELECT DISTINCT h.sha256 FROM list_file_hits h JOIN lists l ON l.id = h.list_id WHERE l.policy = 'block'",
        )?;
        let v = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// Hits per file: SHA-256 → (list ID, value, category, label, distance).
    pub fn file_hits_for(&self, shas: &[String]) -> Result<BTreeMap<String, Vec<FileHitInfo>>> {
        let mut out: BTreeMap<String, Vec<FileHitInfo>> = BTreeMap::new();
        let mut st = self.conn().prepare(
            "SELECT h.list_id, h.value, h.category, h.label, h.distance FROM list_file_hits h WHERE h.sha256 = ?1 ORDER BY h.list_id, h.value",
        )?;
        for sha in shas {
            let v: Vec<FileHitInfo> = st
                .query_map([sha], |r| {
                    Ok(FileHitInfo {
                        list_id: r.get(0)?,
                        value: r.get(1)?,
                        category: r.get(2)?,
                        label: r.get(3)?,
                        distance: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            if !v.is_empty() {
                out.insert(sha.clone(), v);
            }
        }
        Ok(out)
    }

    /// Hits of a record.
    pub fn record_hits(&self, record_key: &str) -> Result<Vec<FileHitInfo>> {
        let mut st = self.conn().prepare(
            "SELECT h.list_id, h.value, h.category, \
               (SELECT max(f.label) FROM list_file_hits f WHERE f.list_id = h.list_id AND f.value = h.value), h.distance \
             FROM list_hits h WHERE h.record_key = ?1 ORDER BY h.list_id, h.value",
        )?;
        let v = st
            .query_map([record_key], |r| {
                Ok(FileHitInfo {
                    list_id: r.get(0)?,
                    value: r.get(1)?,
                    category: r.get(2)?,
                    label: r.get(3)?,
                    distance: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileHitInfo {
    pub list_id: i64,
    pub value: String,
    pub category: Option<String>,
    pub label: Option<String>,
    pub distance: Option<i64>,
}

/// Access to the sidecar under its lock.
pub type WithNotes<'a> = &'a dyn Fn(&mut dyn FnMut(&Notes) -> Result<()>) -> Result<()>;

/// Runs the matching of a list: reads entries or the NSRL file, matches against the
/// case file and stores the hits. The sidecar is needed only at the start (reading entries) and at the
/// end (writing hits); `with_notes` encapsulates the lock.
pub fn run_match(
    case: &Connection,
    with_notes: WithNotes,
    id: i64,
    case_sha256: Option<&str>,
    progress: Progress,
) -> Result<ListInfo> {
    // Hash lists: the case hashes first (without the lock), so that the entries can be matched
    // while they are read instead of being held in memory (up to `MAX_ENTRIES`, ~1 GB).
    let mut kind = None;
    with_notes(&mut |n| {
        kind = n.list(id)?.map(|l| l.kind);
        Ok(())
    })?;
    let hashes = if kind.as_deref() == Some("hash") {
        match CaseHashes::load(case) {
            Ok(h) => Some(h),
            Err(e) => {
                let msg = e.to_string();
                with_notes(&mut |n| n.set_list_status(id, "error", Some(&msg)))?;
                return Err(e);
            }
        }
    } else {
        None
    };
    let mut info = None;
    let mut entries = vec![];
    // Hits of a hash list matched while reading its entries.
    let mut streamed: Option<Vec<FileHit>> = None;
    with_notes(&mut |n| {
        let l = n
            .list(id)?
            .ok_or_else(|| CaseError::Other(format!("The list {id} does not exist")))?;
        let mut read = 0usize;
        if l.format != "nsrl" {
            match (&hashes, l.kind.as_str()) {
                (Some(h), "hash") => {
                    let mut hits = vec![];
                    read = match_stored_entries(n, id, h, &mut hits)?;
                    streamed = Some(hits);
                }
                _ => {
                    entries = n.entries(id)?;
                    read = entries.len();
                }
            }
        }
        // Portable case without list entries (ADR 0032): the hits come from the sender. A
        // match without entries would empty them, so cancel beforehand and change nothing.
        let stripped = if l.format == "nsrl" {
            l.source.is_none() && l.matched_at.is_some()
        } else {
            read == 0 && l.entries > 0
        };
        if stripped {
            return Err(CaseError::Other(
                "The entries of this list were not handed over with the case; the hits come from the sender. Import the list again for a new match.".into(),
            ));
        }
        n.set_list_status(id, "matching", None)?;
        info = Some(l);
        Ok(())
    })?;
    let Some(l) = info else {
        return Err(CaseError::Other(format!("The list {id} does not exist")));
    };
    let result = (|| -> Result<(Vec<FileHit>, Vec<RecordHit>, Option<u64>)> {
        match l.kind.as_str() {
            "keyword" => Ok((vec![], match_keywords(case, &entries, progress)?, None)),
            "pdq" => {
                // The case file has attached the sidecar as `notes` (hashes computed later).
                let files = crate::similarity::match_pdq_entries(case, &entries)?;
                let records = records_for_files(case, &files)?;
                Ok((files, records, None))
            }
            _ => {
                let loaded;
                let hashes = match &hashes {
                    Some(h) => h,
                    None => {
                        loaded = CaseHashes::load(case)?;
                        &loaded
                    }
                };
                let (files, scanned) = if let Some(hits) = streamed.take() {
                    (dedup_file_hits(hits), None)
                } else if l.format == "nsrl" {
                    let src = l
                        .source
                        .as_deref()
                        .ok_or_else(|| CaseError::Other("NSRL list without a file path".into()))?;
                    let (f, n) = match_nsrl(Path::new(src), hashes, progress)?;
                    (f, Some(n))
                } else {
                    (match_entries(hashes, &entries), None)
                };
                let records = records_for_files(case, &files)?;
                Ok((files, records, scanned))
            }
        }
    })();
    // Entries replaced during the match (`replace_entries`): the result belongs to the old ones.
    // The list stays "stale" for the next match instead of showing old hits as ready.
    let replaced =
        |n: &Notes| -> Result<bool> { Ok(n.list(id)?.is_some_and(|l| l.status == "stale")) };
    match result {
        Ok((files, records, scanned)) => {
            with_notes(&mut |n| match replaced(n)? {
                true => Ok(()),
                false => n.store_hits(id, &files, &records, scanned, case_sha256),
            })?;
        }
        Err(e) => {
            let msg = e.to_string();
            with_notes(&mut |n| match replaced(n)? {
                true => Ok(()),
                false => n.set_list_status(id, "error", Some(&msg)),
            })?;
            return Err(e);
        }
    }
    let mut out = None;
    with_notes(&mut |n| {
        out = n.list(id)?;
        Ok(())
    })?;
    out.ok_or_else(|| CaseError::Other(format!("The list {id} does not exist")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// G4: values only, the rules of the index (phrases, prefix of the last token, all phrases,
    /// case and Latin diacritics folded); unreadable JSON counts as a match.
    #[test]
    fn values_match_follows_the_index_rules_over_values_only() {
        let d = r#"{"media_size":null,"body":"Treffen am Nordtor, Zürich","n":12.5,"ok":true}"#;
        let q = |s: &str| fts_query(s).expect("q");
        assert!(!values_match(d, &q("media_size")));
        assert!(!values_match(d, &q("null")));
        assert!(!values_match(d, &q("body")));
        assert!(values_match(d, &q("nordt")));
        assert!(values_match(d, &q("treffen am")));
        assert!(values_match(d, &q("zurich")));
        assert!(values_match(d, &q("ZÜRICH 12")));
        assert!(values_match(d, &q("true")));
        assert!(!values_match(d, &q("nordtor fehlt")));
        assert!(values_match("not json", &q("x")));
        let keys = key_tokens(["media_size", "body"]);
        assert!(needs_values_check(&q("media_size"), &keys));
        assert!(needs_values_check(&q("nul"), &keys));
        assert!(needs_values_check(&q("bo"), &keys));
        assert!(!needs_values_check(&q("nordtor"), &keys));
        assert_eq!(fts_phrases(&q(r#"a"b c"#)), [r#"a"b"#, "c"]);
    }

    #[test]
    fn detects_formats() {
        assert_eq!(detect_format(b"SQLite format 3\0abc"), Format::Nsrl);
        assert_eq!(
            detect_format(b"\"SHA-1\",\"MD5\",\"CRC32\",\"FileName\"\n"),
            Format::Nsrl
        );
        assert_eq!(detect_format(b"{\"value\":[]}"), Format::Vics);
        assert_eq!(detect_format(b"name;sha256;category\n"), Format::Csv);
        assert_eq!(
            detect_format(b"d41d8cd98f00b204e9800998ecf8427e\n"),
            Format::Lines
        );
    }

    #[test]
    fn parses_lines_csv_and_vics() {
        let p = parse_hash_list(
            Kind::Hash,
            Format::Lines,
            "# Kommentar\nD41D8CD98F00B204E9800998ECF8427E leer\nkein-hash\n\n".as_bytes(),
        )
        .expect("lines");
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].algo, "md5");
        assert_eq!(p.entries[0].value, "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(p.entries[0].label.as_deref(), Some("leer"));
        assert_eq!(p.rejected, 1);

        let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let csv = format!("Name;SHA-256;Kategorie\n\"a;b.jpg\";{sha};2\nx;zz;1\n");
        let p = parse_hash_list(Kind::Hash, Format::Csv, csv.as_bytes()).expect("csv");
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].label.as_deref(), Some("a;b.jpg"));
        assert_eq!(p.entries[0].category.as_deref(), Some("2"));
        assert_eq!(p.rejected, 1);

        let vics = format!(
            "{{\"value\":[{{\"Media\":[{{\"MediaID\":1,\"Category\":1,\"MD5\":\"d41d8cd98f00b204e9800998ecf8427e\",\"SHA256\":\"{sha}\",\"Name\":\"x.jpg\"}},{{\"MediaID\":2}}]}}]}}"
        );
        let p = parse_hash_list(Kind::Hash, Format::Vics, vics.as_bytes()).expect("vics");
        assert_eq!(p.entries.len(), 2);
        assert!(
            p.entries
                .iter()
                .all(|e| e.category.as_deref() == Some("1") && e.label.as_deref() == Some("x.jpg"))
        );
        assert_eq!(p.rejected, 1);
    }

    #[test]
    fn parses_keywords() {
        let p = parse_keyword_list(
            "Bitcoin\n/\\d{4}-\\d{4}/\nre:([\n???\nTreffpunkt\tOrt\n".as_bytes(),
        )
        .expect("keywords");
        let algos: Vec<&str> = p.entries.iter().map(|e| e.algo.as_str()).collect();
        assert_eq!(algos, ["term", "regex", "term"]);
        assert_eq!(p.entries[2].label.as_deref(), Some("Ort"));
        assert_eq!(p.rejected, 2);
    }

    #[test]
    fn case_hashes_find_files_by_every_hash() {
        let c = Connection::open_in_memory().expect("db");
        let sha = |n: u8| format!("{:02x}", n).repeat(32);
        let md5 = |n: u8| format!("{:02x}", n).repeat(16);
        let sha1 = |n: u8| format!("{:02x}", n).repeat(20);
        c.execute_batch("CREATE TABLE media (sha256 TEXT, md5 TEXT, sha1 TEXT); CREATE TABLE source_files (sha256 TEXT, md5 TEXT, sha1 TEXT);")
            .expect("tables");
        let add = |t: &str, s: &str, m: &str, x: Option<&str>| {
            c.execute(
                &format!("INSERT INTO {t} VALUES (?1, ?2, ?3)"),
                params![s, m, x],
            )
            .expect("row");
        };
        // Upper case is folded; the same file as medium and source file counts once.
        add("media", &sha(1).to_uppercase(), &md5(1), Some(&sha1(1)));
        add("source_files", &sha(1), &md5(1), Some(&sha1(1)));
        // Two files with the same MD5 (collision): both are found.
        add("source_files", &sha(2), &md5(9), None);
        add("source_files", &sha(3), &md5(9), Some(""));
        // MD5 not selected (empty) and a foreign, non-hex value (not kept: it cannot match).
        add("source_files", &sha(4), "", None);
        add("source_files", "odd", "alsoodd", None);
        let h = CaseHashes::load(&c).expect("load");
        assert_eq!(h.files, 4);
        assert_eq!(h.get(&sha(1)), [sha(1)]);
        assert_eq!(h.get(&md5(1)), [sha(1)]);
        assert_eq!(h.get(&sha1(1)), [sha(1)]);
        assert_eq!(h.get(&md5(9)), [sha(2), sha(3)]);
        assert_eq!(h.get(&sha(4)), [sha(4)]);
        assert!(h.get("").is_empty());
        assert!(h.get(&md5(4)).is_empty());
        assert!(h.get("odd").is_empty());
        assert!(h.get("alsoodd").is_empty());
        add("source_files", &sha(0xab), "", None);
        let h = CaseHashes::load(&c).expect("load");
        assert_eq!(h.get(&sha(0xab)), [sha(0xab)]);
        assert_eq!(h.get(&sha(0xab).to_uppercase()), [sha(0xab)], "either case");
        let keys: Vec<HashKey> = h.keys().collect();
        assert_eq!(keys.len(), 2 + 1 + 5);
        assert!(keys.iter().all(|k| h.contains(k)));
    }

    #[test]
    fn nsrl_csv_is_streamed() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("NSRLFile.txt");
        std::fs::write(
            &path,
            "\"SHA-1\",\"MD5\",\"CRC32\",\"FileName\",\"FileSize\"\n\"DA39A3EE5E6B4B0D3255BFEF95601890AFD80709\",\"D41D8CD98F00B204E9800998ECF8427E\",\"00000000\",\"empty.txt\",0\n",
        )
        .expect("write");
        let mut h = CaseHashes::default();
        h.add("d41d8cd98f00b204e9800998ecf8427e", &"e3".repeat(32));
        let (hits, n) = match_nsrl(&path, &h, &|_| false).expect("nsrl");
        assert_eq!(n, 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].label.as_deref(), Some("empty.txt"));
        assert_eq!(hits[0].category.as_deref(), Some("NSRL"));
    }

    #[test]
    fn nsrl_sqlite_is_not_a_case_file() {
        // RDS from version 3: SQLite with table FILE, without the `meta` of a case file.
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("RDS_modern.db");
        {
            let c = Connection::open(&path).expect("db");
            c.execute_batch(
                "CREATE TABLE FILE (sha256 VARCHAR, sha1 VARCHAR, md5 VARCHAR, crc32 VARCHAR, file_name VARCHAR, file_size INTEGER, package_id INTEGER);
                 INSERT INTO FILE VALUES ('E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855', 'DA39A3EE5E6B4B0D3255BFEF95601890AFD80709', 'D41D8CD98F00B204E9800998ECF8427E', '00000000', 'empty.txt', 0, 1);
                 INSERT INTO FILE VALUES ('00', '00', '00', '00000000', 'other.txt', 1, 1);",
            )
            .expect("rows");
        }
        let mut h = CaseHashes::default();
        h.add("d41d8cd98f00b204e9800998ecf8427e", &"e3".repeat(32));
        let (hits, n) = match_nsrl(&path, &h, &|_| false).expect("nsrl sqlite");
        assert_eq!(n, 2);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].algo, "md5");
        assert_eq!(hits[0].label.as_deref(), Some("empty.txt"));

        // Table FILE without a hash column: understandable error instead of an SQL syntax error.
        let bad = dir.path().join("bad.db");
        Connection::open(&bad)
            .expect("db")
            .execute_batch("CREATE TABLE FILE (file_name VARCHAR);")
            .expect("table");
        let e = match_nsrl(&bad, &h, &|_| false).expect_err("without hash column");
        assert!(e.to_string().contains("column"), "{e}");
    }

    /// RDS 3 with an index on every hash column: the case values are looked up instead of
    /// reading the table; same hits (first row of a value in table order) and the same count.
    #[test]
    fn nsrl_sqlite_index_lookup_matches_scan() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("RDS_modern.db");
        let sha = "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855";
        let c = Connection::open(&path).expect("db");
        c.execute_batch(&format!(
            "CREATE TABLE FILE (sha256 VARCHAR, sha1 VARCHAR, md5 VARCHAR, crc32 VARCHAR, file_name VARCHAR, file_size INTEGER, package_id INTEGER);
             INSERT INTO FILE VALUES ('00', 'DA39A3EE5E6B4B0D3255BFEF95601890AFD80709', '11', '0', 'first.txt', 0, 1);
             INSERT INTO FILE VALUES ('{sha}', 'DA39A3EE5E6B4B0D3255BFEF95601890AFD80709', 'D41D8CD98F00B204E9800998ECF8427E', '0', 'second.txt', 0, 1);
             INSERT INTO FILE VALUES ('22', '22', 'd41d8cd98f00b204e9800998ecf8427e', '0', 'lower.txt', 0, 1);
             INSERT INTO FILE VALUES ('33', '33', '33', '0', 'other.txt', 1, 1);"
        ))
        .expect("rows");
        let mut h = CaseHashes::default();
        let case_sha = sha.to_ascii_lowercase();
        h.add(&case_sha, &case_sha);
        h.add("d41d8cd98f00b204e9800998ecf8427e", &case_sha);
        h.add("da39a3ee5e6b4b0d3255bfef95601890afd80709", &case_sha);
        h.add("cafebabecafebabecafebabecafebabe", &"e4".repeat(32));
        let scan = match_nsrl(&path, &h, &|_| false).expect("scan");
        for col in ["sha256", "sha1", "md5"] {
            c.execute_batch(&format!("CREATE INDEX FILE_{col} ON FILE({col});"))
                .expect("index");
        }
        let algos = ["sha256", "sha1", "md5"];
        assert!(
            nsrl_lookups(&c, &algos, "file_name")
                .expect("plan")
                .is_some()
        );
        let lookup = match_nsrl(&path, &h, &|_| false).expect("lookup");
        assert_eq!(scan, lookup);
        assert_eq!(scan.1, 4);
        let labels: Vec<(&str, Option<&str>)> = scan
            .0
            .iter()
            .map(|f| (f.algo.as_str(), f.label.as_deref()))
            .collect();
        // Per value the first row in table order: sha1 from "first.txt", md5 from "second.txt".
        assert_eq!(
            labels,
            [
                ("md5", Some("second.txt")),
                ("sha1", Some("first.txt")),
                ("sha256", Some("second.txt")),
            ]
        );
        // Only some columns indexed: the table is read.
        c.execute_batch("DROP INDEX FILE_md5;").expect("drop");
        assert!(
            nsrl_lookups(&c, &algos, "file_name")
                .expect("plan")
                .is_none()
        );
    }

    /// Storing from a source reads it again while inserting: same rows and counts as the
    /// parsed list; a file changed in between is refused without touching the entries.
    #[test]
    fn entries_are_stored_while_reading_the_source() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open_unbound(&dir.path().join("notes.db")).expect("notes");
        let path = dir.path().join("list.csv");
        let body = "Name;MD5;Kategorie\n\"a;b.jpg\";D41D8CD98F00B204E9800998ECF8427E;2\nx;zz;1\n# c\ny;00000000000000000000000000000001;\n";
        std::fs::write(&path, body).expect("write");
        let src = read_list_file(Kind::Hash, None, &path).expect("read");
        assert_eq!(src.format, Format::Csv);
        let s = src.summary.clone().expect("summary");
        assert_eq!((s.entries, s.rejected), (2, 1));
        assert_eq!(
            src.sha256.as_deref(),
            crate::file_sha256(&path).ok().as_deref()
        );
        let l = create_from_source(&n, "L", Kind::Hash, Policy::Alert, &src, "t").expect("create");
        assert_eq!((l.entries, l.rejected), (2, 1));
        let want = parse_hash_list(Kind::Hash, Format::Csv, body.as_bytes()).expect("parse");
        assert_eq!(n.entries(l.id).expect("entries"), want.entries);

        // Pasted text: the same.
        let t = read_list_text(Kind::Hash, None, body).expect("text");
        let l2 = create_from_source(&n, "T", Kind::Hash, Policy::Alert, &t, "t").expect("create");
        assert_eq!(n.entries(l2.id).expect("entries"), want.entries);

        // Changed after the first pass: refused, the stored entries stay.
        std::fs::write(&path, body.replace("0001", "0002")).expect("rewrite");
        let e = n.set_entries_from(l.id, &src).expect_err("changed");
        assert!(e.to_string().contains("changed"), "{e}");
        assert_eq!(n.entries(l.id).expect("entries"), want.entries);
    }

    /// Entries replaced while a match runs: its result belongs to the old ones, so the list stays
    /// stale (for the next match) instead of showing old hits as ready.
    #[test]
    fn replaced_entries_are_not_ready_with_old_hits() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open_unbound(&dir.path().join("notes.db")).expect("notes");
        let case = Connection::open_in_memory().expect("db");
        case.execute_batch(
            "CREATE TABLE artifacts (id INTEGER PRIMARY KEY, record_key TEXT, data TEXT); \
             CREATE VIRTUAL TABLE artifacts_fts USING fts5(data); \
             INSERT INTO artifacts VALUES (1, 'k1', '{\"x\":\"alpha\"}'); \
             INSERT INTO artifacts_fts(rowid, data) VALUES (1, '{\"x\":\"alpha\"}');",
        )
        .expect("tables");
        let old = read_list_text(Kind::Keyword, None, "alpha\n").expect("old");
        let new = read_list_text(Kind::Keyword, None, "beta\n").expect("new");
        let l = create_from_source(&n, "L", Kind::Keyword, Policy::Alert, &old, "t").expect("list");
        let matching = std::cell::Cell::new(false);
        let replacing = |f: &mut dyn FnMut(&Notes) -> Result<()>| {
            // The first access after the list went to "matching" is the one storing the hits.
            if matching.get() {
                matching.set(false);
                n.set_entries_from(l.id, &new)?;
            }
            f(&n)?;
            matching.set(n.list(l.id)?.is_some_and(|l| l.status == "matching"));
            Ok(())
        };
        run_match(&case, &replacing, l.id, None, &|_| false).expect("match");
        let after = n.list(l.id).expect("list").expect("there");
        assert_eq!((after.status.as_str(), after.hits), ("stale", 0));
        run_match(&case, &|f| f(&n), l.id, None, &|_| false).expect("match");
        let after = n.list(l.id).expect("list").expect("there");
        assert_eq!((after.status.as_str(), after.hits), ("ready", 0));
    }

    /// A deleted list's id is never handed out again, also in sidecars from before the counter.
    #[test]
    fn deleted_list_ids_are_not_reused() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open_unbound(&dir.path().join("notes.db")).expect("notes");
        let new = |name| NewList {
            name,
            kind: Kind::Keyword,
            policy: Policy::Alert,
            format: Format::Lines,
            source: None,
            source_sha256: None,
            source_size: None,
        };
        let a = n.create_list(&new("A"), "t").expect("a");
        let b = n.create_list(&new("B"), "t").expect("b");
        n.delete_list(b.id).expect("delete");
        let c = n.create_list(&new("C"), "t").expect("c");
        assert_eq!((a.id, b.id, c.id), (1, 2, 3));
        // Sidecar without the counter: the activity log still knows list 3.
        n.delete_list(c.id).expect("delete");
        n.conn()
            .execute("DELETE FROM meta WHERE key = 'lists_last_id'", [])
            .expect("meta");
        assert_eq!(n.create_list(&new("D"), "t").expect("d").id, 4);
    }

    /// Every deletion is in the activity log with what the list was, whoever calls.
    #[test]
    fn deleting_a_list_is_logged() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open_unbound(&dir.path().join("notes.db")).expect("notes");
        let new = NewList {
            name: "Known",
            kind: Kind::Hash,
            policy: Policy::Alert,
            format: Format::Lines,
            source: Some("known.txt"),
            source_sha256: Some("abc"),
            source_size: None,
        };
        for by_user in [true, false] {
            let l = n.create_list(&new, "t").expect("list");
            if by_user {
                n.delete_list_as(l.id, "ann").expect("delete");
            } else {
                n.delete_list(l.id).expect("delete");
            }
            // Not there any more: no second entry.
            n.delete_list_as(l.id, "ann").expect("again");
            let log: Vec<_> = n
                .activity(100, None)
                .expect("log")
                .into_iter()
                .filter(|a| a.action == "list.delete" && a.target == Some(format!("list:{}", l.id)))
                .collect();
            assert_eq!(log.len(), 1);
            assert_eq!(
                log[0].detail.as_deref(),
                Some(format!("Known · {} · abc", l.kind).as_str())
            );
            assert_eq!(log[0].author == "ann", by_user);
        }
    }

    /// The MD5 of a file is found although its medium row (without MD5) comes first.
    #[test]
    fn case_hashes_take_each_algorithm_from_the_row_that_has_it() {
        let c = Connection::open_in_memory().expect("db");
        let (sha, md5, sha1) = ("a".repeat(64), "b".repeat(32), "c".repeat(40));
        c.execute_batch(&format!(
            "CREATE TABLE media (sha256 TEXT, md5 TEXT, sha1 TEXT); \
             CREATE TABLE source_files (sha256 TEXT, md5 TEXT, sha1 TEXT); \
             INSERT INTO media VALUES ('{sha}', '', '{sha1}'); \
             INSERT INTO source_files VALUES ('{sha}', '{md5}', '{}'), ('{sha}', '{md5}', NULL);",
            "d".repeat(40)
        ))
        .expect("rows");
        let h = CaseHashes::load(&c).expect("load");
        assert_eq!((h.files, h.md5.len(), h.sha1.len()), (1, 1, 1));
        assert_eq!(
            HashKey::Md5(h.md5[0].0),
            HashKey::parse(md5.as_bytes()).expect("md5")
        );
        assert_eq!(
            HashKey::Sha1(h.sha1[0].0),
            HashKey::parse(sha1.as_bytes()).expect("sha1")
        );
    }

    #[test]
    fn hash_keys_parse_hex_of_either_case() {
        let md5 = "d41d8cd98f00b204e9800998ecf8427e";
        let k = HashKey::parse(md5.as_bytes()).expect("md5");
        assert_eq!(HashKey::parse(md5.to_ascii_uppercase().as_bytes()), Some(k));
        assert_eq!(k.algo(), "md5");
        assert_eq!(k.bytes()[0], 0xd4);
        assert_eq!(k.bytes()[15], 0x7e);
        for bad in [
            "d41d8cd98f00b204e9800998ecf8427g",
            "d41d8cd98f00b204e9800998ecf8427",
            " 41d8cd98f00b204e9800998ecf8427e",
        ] {
            assert_eq!(HashKey::parse(bad.as_bytes()), None, "{bad}");
        }
        assert!(HashKey::parse(&[b'f'; 40]).is_some_and(|k| k.algo() == "sha1"));
        assert!(HashKey::parse(&[b'0'; 64]).is_some_and(|k| k.algo() == "sha256"));
        assert_eq!(HashKey::parse(&[0xFF; 32]), None);
    }

    /// The field ranges of the NSRL fast path split like `split_csv`.
    #[test]
    fn csv_fields_split_like_split_csv() {
        for line in [
            r#""A","B","C""#,
            r#"a;b;"c;d",e"#,
            r#""a,b",x;y,"c""d",e"#,
            r#""""",,"x"""#,
            "",
            r#"  " spaced " , 12 "#,
        ] {
            let want = split_csv(line);
            let mut f = vec![];
            csv_fields(line.as_bytes(), usize::MAX - 1, &mut f);
            let got: Vec<String> = f.iter().map(|&(s, e)| line[s..e].to_string()).collect();
            assert_eq!(got.len(), want.len(), "{line}");
            for (g, w) in got.iter().zip(&want) {
                // Unquoting aside, the same field (checked where the field has no escaped
                // or inner quotes).
                let plain = !g.contains("\"\"");
                let g = g.trim().trim_matches('"').trim();
                if plain && !g.contains('"') {
                    assert_eq!(g, w.as_str(), "{line}");
                }
            }
        }
    }

    #[test]
    fn labels_in_other_encodings_do_not_abort() {
        // File name in Latin-1 (0xE4 = ä): the line counts, the label carries a replacement character.
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("NSRLFile.txt");
        let mut raw = b"\"SHA-1\",\"MD5\",\"CRC32\",\"FileName\"\r\n\"DA39A3EE5E6B4B0D3255BFEF95601890AFD80709\",\"00000000000000000000000000000000\",\"00000000\",\"B\xE4r.txt\"\r\n".to_vec();
        raw.extend_from_slice(b"\"0000000000000000000000000000000000000000\",\"D41D8CD98F00B204E9800998ECF8427E\",\"00000000\",\"empty.txt\"\r\n");
        std::fs::write(&path, &raw).expect("write");
        let mut h = CaseHashes::default();
        h.add("d41d8cd98f00b204e9800998ecf8427e", &"e3".repeat(32));
        h.add("da39a3ee5e6b4b0d3255bfef95601890afd80709", &"e4".repeat(32));
        let (hits, n) = match_nsrl(&path, &h, &|_| false).expect("nsrl");
        assert_eq!(n, 2);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].label.as_deref(), Some("B\u{fffd}r.txt"));

        let p = parse_hash_list(
            Kind::Hash,
            Format::Lines,
            &b"d41d8cd98f00b204e9800998ecf8427e B\xE4r.txt\r\n"[..],
        )
        .expect("lines");
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].label.as_deref(), Some("B\u{fffd}r.txt"));
        let p = parse_hash_list(
            Kind::Hash,
            Format::Csv,
            &b"md5;name\nd41d8cd98f00b204e9800998ecf8427e;B\xE4r.txt\n"[..],
        )
        .expect("csv");
        assert_eq!(p.entries.len(), 1);
        // Terms on the other hand are never silently changed.
        assert!(parse_keyword_list(&b"B\xE4r\n"[..]).is_err());
    }

    #[test]
    fn empty_regex_is_rejected() {
        // `re:` without an expression would match every record.
        let p = parse_keyword_list("re:\nre:   \nre:a+\n".as_bytes()).expect("keywords");
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].value, "a+");
        assert_eq!(p.rejected, 2);
    }

    /// Records for file hits: the file system records of a matched source file (via
    /// `segments`, and the same without them for old case files) and records with a matched medium.
    #[test]
    fn records_for_files_via_segments_and_media() {
        use crate::{ArtifactRow, CaseWriter, MediaRow, SourceFileRow};
        let yaml = |id: &str, pkg: &str| {
            format!(
                "schema: 1\nid: {id}\nversion: 1\napp: {{ package: {pkg}, versions: [] }}\nplatform: android\n\
                 category: messaging\nsource: {{ kind: sqlite, path_glob: \"a.db\", query: \"SELECT 1 AS id\" }}\n\
                 fields:\n  id: {{ from: id, type: string, key: true }}\n\
                 fixtures: [fixtures/x/a.db]\nground_truth: [truth/x/t.jsonl]\n"
            )
        };
        let fs_yaml = yaml("android/filesystem/timestamps", "filesystem");
        let chat_yaml = yaml("android/com.example.chat/messages", "com.example.chat");
        let fs = flown6_catalog::parse_yaml(&fs_yaml).expect("yaml");
        let chat = flown6_catalog::parse_yaml(&chat_yaml).expect("yaml");
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("case.db");
        let w = CaseWriter::create(&path).expect("create");
        w.add_description(&fs.id, 1, "a", &fs_yaml).expect("desc");
        w.add_description(&chat.id, 1, "b", &chat_yaml)
            .expect("desc");
        let sha = |c: char| c.to_string().repeat(64);
        let mut sfs = vec![];
        for (i, c) in ['a', 'b', 'c'].into_iter().enumerate() {
            sfs.push(
                w.add_source_file(&SourceFileRow {
                    path: format!("data/f{i}"),
                    size: 1,
                    sha256: sha(c),
                    md5: String::new(),
                    sha1: None,
                    mtime: None,
                    ctime: None,
                    atime: None,
                    btime: None,
                    inode: None,
                    local_times: None,
                    ..Default::default()
                })
                .expect("sf"),
            );
        }
        let row = |d: &str, sf: i64, r: &str| ArtifactRow {
            description_id: d.into(),
            source_file_id: sf,
            source_ref: r.into(),
            ts: None,
            data: format!(r#"{{"id":"{r}"}}"#),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        };
        // A chat record with an attachment, then one file system record per file.
        let msg = w
            .add_artifact(&row(&chat.id, sfs[0], "rowid:1"))
            .expect("a");
        w.add_media(&MediaRow {
            sha256: sha('d'),
            md5: String::new(),
            sha1: None,
            mime: None,
            size: 1,
            source_file_id: None,
            offset: None,
            length: None,
            thumb: None,
            perceptual: None,
        })
        .expect("media");
        w.link_media(msg, &sha('d'), "attachment").expect("link");
        for (i, sf) in sfs.iter().enumerate() {
            w.add_artifact(&row(&fs.id, *sf, &format!("file:{i}")))
                .expect("a");
        }
        w.finish(&[&fs, &chat]).expect("finish");

        let hit = |s: String| FileHit {
            sha256: s.clone(),
            algo: "sha256".into(),
            value: s,
            category: None,
            label: None,
            distance: None,
        };
        let hits = vec![hit(sha('b')), hit(sha('d'))];
        let keys = |conn: &Connection| -> Vec<(String, String)> {
            let key_of = |id: &str, d: &str| -> String {
                conn.query_row(
                    "SELECT record_key FROM artifacts WHERE source_ref = ?1 AND description_id = ?2",
                    [id, d],
                    |r| r.get(0),
                )
                .expect("key")
            };
            let mut want = vec![
                (key_of("file:1", &fs.id), sha('b')),
                (key_of("rowid:1", &chat.id), sha('d')),
            ];
            want.sort();
            want
        };
        let got = |conn: &Connection| -> Vec<(String, String)> {
            records_for_files(conn, &hits)
                .expect("records")
                .into_iter()
                .map(|h| (h.record_key, h.value))
                .collect()
        };
        let conn = crate::open_read_only(&path).expect("open");
        assert!(has_table(&conn, "segments").expect("table"));
        assert_eq!(got(&conn), keys(&conn));
        drop(conn);
        // Without `segments` (case file before schema 5): same result.
        Connection::open(&path)
            .expect("rw")
            .execute_batch("DROP TABLE segments;")
            .expect("drop");
        let conn = crate::open_read_only(&path).expect("open");
        assert_eq!(got(&conn), keys(&conn));
    }
}
