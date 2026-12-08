//! Extractors, one per `source.kind`.
//!
//! Deviation from the sketch in section 4 (`fn rows(...) -> Iterator<Row>`): extractors deliver
//! rows via a callback instead of as an iterator, so that SQLite statements and parsed trees can be
//! streamed without lifetime acrobatics. Semantics and order are the same.

pub mod binary;
pub mod crashdump;
pub mod crypto;
pub mod email;
pub mod ese;
pub mod evtx;
pub mod export;
pub mod file;
pub mod files;
pub mod fsevents;
pub mod git;
mod jami;
pub mod leveldb;
pub mod lnk;
pub mod mdplist;
pub mod onenote;
pub mod outlook;
pub mod plist;
pub mod prefetch;
pub mod registry;
pub mod segb;
pub mod shared;
pub mod shell_history;
pub mod shellbags;
pub mod shimcache;
pub mod sqlite;
pub mod sqlite_carve;
pub mod sqlite_history;
pub mod table;
pub mod text;
pub mod tree;
pub mod usnjrnl;
pub mod xml;

use crate::value::Value;
use flown6_catalog::{Requires, Source, SourceKind};
use flown6_image::{Entry, ImageSource, ReadSeek};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::SeekFrom;
use std::path::Path;

/// An extracted row before typing.
#[derive(Debug, Clone)]
pub struct Row {
    /// Location in the file: `rowid:<n>` | `row:<n>` | JSONPath | `key:<hex>` (LevelDB) |
    /// `key:<value>` (SQLite without rowid: value of the `key: true` field) | `offset:len`.
    pub source_ref: String,
    pub node: Value,
    pub key: Option<String>,
    pub index: Option<usize>,
}

/// Context of an extractor call.
pub struct ExtractCtx<'a> {
    pub image: &'a dyn ImageSource,
    /// The matched file.
    pub entry: &'a Entry,
    /// `catalog/` root (for `.ksy` files).
    pub catalog_root: &'a Path,
    /// Shared SQLite copies of a run; without them every call copies for itself.
    pub sqlite_copies: Option<&'a sqlite::SqliteCopies>,
    /// Shared preliminary work per file (evtx, registry, ESE, plist); without it every call reads for itself.
    pub shared: Option<&'a shared::ParseCache>,
    /// Does the consumer of the rows read the top-level key (see [`reads_key`])? Only
    /// then may `records` omit the shared part from the individual rows; `None`: unknown,
    /// every row stays complete.
    pub row_reads: Option<&'a dyn Fn(&str) -> bool>,
    /// Name of the variant that matched; set by the extractor.
    pub variant: RefCell<Option<String>>,
    /// Keychain for encrypted sources (`source.cipher`), if present.
    pub keychain: Option<&'a crate::keychain::Keychain>,
    /// Only the row with this `source_ref` is wanted (reading back one record's source row,
    /// [`crate::raw::source_row`]). Extractors that can find it directly may skip the other
    /// rows; a speed-up only, callers still pick the row by its `source_ref`.
    pub only_ref: Option<&'a str>,
    /// Result column of the description's `key: true` field (SQLite,
    /// [`sqlite::key_column`]): grain table of the rowid and reference of rows without rowid.
    pub key_column: Option<&'a str>,
    /// What the extractor reports about the file besides its rows; set by the extractor.
    pub report: RefCell<ExtractReport>,
}

/// What an extractor reports about a file besides its rows (ADR 0088).
#[derive(Debug, Default)]
pub struct ExtractReport {
    /// Limits that left the reading incomplete without failing it (e.g. WAL history capped):
    /// `run.json` › `results[].files[].notes` and `description_files.detail.notes`.
    pub notes: Vec<String>,
    /// `source_ref`s of rows whose content exists only in the SQLite WAL next to the database, not
    /// in the main file (`artifacts.origin = 'wal'`).
    pub wal_only: std::collections::HashSet<String>,
}

impl ExtractReport {
    /// Adds a note once.
    pub fn note(&mut self, text: impl Into<String>) {
        let t = text.into();
        if !self.notes.contains(&t) {
            self.notes.push(t);
        }
    }
}

/// The file is readable, but the description file does not cover its structure.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Uncovered {
    pub reason: String,
    /// For SQLite: existing tables and columns, basis for the missing variant.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tables: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("Image: {0}")]
    Image(#[from] flown6_image::ImageError),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("Query rejected: {0}")]
    Query(String),
    #[error("Structure not covered: {}", .0.reason)]
    Uncovered(Uncovered),
    #[error("{kind}: {detail}")]
    Format { kind: &'static str, detail: String },
    #[error("File too large for {kind} ({size} bytes, limit {limit})")]
    TooLarge {
        kind: &'static str,
        size: u64,
        limit: u64,
    },
}

impl ExtractError {
    pub fn format(kind: &'static str, detail: impl Into<String>) -> ExtractError {
        ExtractError::Format {
            kind,
            detail: detail.into(),
        }
    }
}

pub type Emit<'a> = dyn FnMut(Row) -> Result<(), ExtractError> + 'a;

/// Upper limit for files that are loaded completely into memory (plist/json/xml/binary).
pub const MAX_IN_MEMORY: u64 = 512 * 1024 * 1024;

pub trait Extractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError>;
}

/// The extractor for a source kind.
pub fn for_kind(kind: SourceKind) -> Box<dyn Extractor> {
    Box::new(Variants(Box::new(Decoding(inner_for_kind(kind)))))
}

/// Selects the variant for tree and binary sources. Whether it matches only shows in the rows, so
/// they are buffered; for these source kinds the file is in memory anyway. SQLite selects
/// by itself; a look at the schema is enough there.
struct Variants(Box<dyn Extractor>);

impl Extractor for Variants {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if spec.variants.is_empty() || spec.kind == SourceKind::Sqlite {
            return self.0.rows(file, spec, ctx, emit);
        }
        // Findings per variant: read errors and missing paths, so that none is lost.
        let mut failures: Vec<(String, ExtractError)> = Vec::new();
        let mut missing = Vec::new();
        for v in &spec.variants {
            file.seek(SeekFrom::Start(0))?;
            let mut rows = Vec::new();
            let res = self.0.rows(file, &spec.for_variant(v), ctx, &mut |r| {
                rows.push(r);
                Ok(())
            });
            let lacking: Vec<&str> = match &v.requires {
                Requires::Paths(paths) => paths
                    .iter()
                    .filter(|p| !rows.iter().any(|r| has_path(r, p)))
                    .map(String::as_str)
                    .collect(),
                Requires::Tables(_) => Vec::new(),
            };
            if !rows.is_empty() && lacking.is_empty() {
                *ctx.variant.borrow_mut() = Some(v.name.clone());
                for mut r in rows {
                    apply_map(&v.map, &mut r);
                    emit(r)?;
                }
                return res;
            }
            match res {
                Err(e) => failures.push((v.name.clone(), e)),
                Ok(()) if !rows.is_empty() => {
                    missing.push(format!("{}: {} missing", v.name, lacking.join(", ")));
                }
                Ok(()) => {}
            }
        }
        if failures.len() == 1
            && missing.is_empty()
            && let Some((_, e)) = failures.pop()
        {
            return Err(e);
        }
        if !failures.is_empty() {
            let mut parts: Vec<String> =
                failures.iter().map(|(n, e)| format!("{n}: {e}")).collect();
            parts.extend(missing);
            return Err(ExtractError::format(
                "variants",
                format!("no variant readable ({})", parts.join("; ")),
            ));
        }
        // Without a single row nothing can be said about the structure (empty file).
        if missing.is_empty() {
            return Ok(());
        }
        Err(ExtractError::Uncovered(Uncovered {
            reason: format!("no variant matches ({})", missing.join("; ")),
            tables: BTreeMap::new(),
        }))
    }
}

fn has_path(row: &Row, path: &str) -> bool {
    match crate::value::lookup(&row.node, row.key.as_deref(), row.index, path) {
        None | Some(Value::Null) => false,
        Some(Value::List(l)) => !l.is_empty(),
        Some(_) => true,
    }
}

fn apply_map(map: &indexmap::IndexMap<String, String>, row: &mut Row) {
    for (name, path) in map {
        let v = crate::value::lookup(&row.node, row.key.as_deref(), row.index, path);
        if let (Value::Map(m), Some(v)) = (&mut row.node, v) {
            m.insert(name.clone(), v);
        }
    }
}

/// `source.where`: path (as with `from`) → regular expression.
fn row_filters(spec: &Source) -> Result<Vec<(String, regex::Regex)>, ExtractError> {
    spec.where_
        .iter()
        .map(|(c, re)| {
            regex::Regex::new(re)
                .map(|r| (c.clone(), r))
                .map_err(|e| ExtractError::format("where", e.to_string()))
        })
        .collect()
}

/// Does the value at the path match the expression? Numbers and booleans as text; missing values
/// never match.
fn matches_filter(row: &Row, path: &str, re: &regex::Regex) -> bool {
    match crate::value::lookup(&row.node, row.key.as_deref(), row.index, path) {
        Some(Value::Text(t)) => re.is_match(&t),
        Some(Value::Int(i)) => re.is_match(&i.to_string()),
        Some(Value::Float(f)) => re.is_match(&f.to_string()),
        Some(Value::Bool(b)) => re.is_match(&b.to_string()),
        _ => false,
    }
}

/// Applies `source.decode` to every row, regardless of the source kind.
struct Decoding(Box<dyn Extractor>);

impl Extractor for Decoding {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        // binary and segb split themselves (before decoding or in the container); text uses
        // `pattern` per row.
        let split = match spec.records.as_deref() {
            Some(r) if !matches!(spec.kind, SourceKind::Binary | SourceKind::Segb) => Some(
                crate::value::parse_path(r)
                    .map_err(|e| ExtractError::format("records", e.to_string()))?,
            ),
            _ => None,
        };
        let pattern = match (&split, spec.pattern.as_deref(), spec.kind) {
            (Some(_), Some(p), k) if k != SourceKind::Text => Some(
                regex::Regex::new(p).map_err(|e| ExtractError::format("pattern", e.to_string()))?,
            ),
            _ => None,
        };
        // `decode` for the hit (`item`, `item_<group>`) applies only after splitting.
        let item_decode: indexmap::IndexMap<String, flown6_catalog::DecodeSteps> = spec
            .decode
            .iter()
            .filter(|(k, _)| {
                k.as_str() == "item" || k.starts_with("item_") || k.starts_with("item.")
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let filters = row_filters(spec)?;
        self.0.rows(file, spec, ctx, &mut |mut row| {
            files::apply(&spec.files, &mut row, ctx);
            crate::proto::apply_decode(&spec.decode, &mut row.node);
            if !filters
                .iter()
                .all(|(path, re)| matches_filter(&row, path, re))
            {
                return Ok(());
            }
            match &split {
                None => emit(row),
                Some(steps) => split_records(
                    row,
                    steps,
                    pattern.as_ref(),
                    &item_decode,
                    ctx.row_reads,
                    emit,
                ),
            }
        })
    }
}

/// `records`: one row per hit of the path in the row; the row stays reachable (`from`
/// relative to it), the hit is under `item`. With `pattern`: one row per hit of the
/// regular expression in the text at this path; `item` is the hit, named groups are added
/// as `item_<name>`. `source_ref`: `<row>/<path>` or `<row>/<path>@<byte-offset>`.
///
/// Every individual row is a copy of the whole row – including the list being split: for
/// a list with n entries, n copies of n entries. If the consumer (`row_reads`) says that it
/// does not read the top-level key under which the hits lie, that part is missing
/// from the individual rows; what the consumer reads stays the same.
fn split_records(
    mut row: Row,
    steps: &[crate::value::Step],
    pattern: Option<&regex::Regex>,
    item_decode: &indexmap::IndexMap<String, flown6_catalog::DecodeSteps>,
    row_reads: Option<&dyn Fn(&str) -> bool>,
    emit: &mut Emit<'_>,
) -> Result<(), ExtractError> {
    if !matches!(row.node, Value::Map(_)) {
        return Ok(());
    }
    let hits: Vec<(String, Value)> = crate::value::select(&row.node, steps)
        .into_iter()
        .map(|s| (s.path, s.value.clone()))
        .collect();
    let Value::Map(base) = &mut row.node else {
        return Ok(());
    };
    // `item…` is set by each individual row itself; if the list lies there, everything stays as before.
    if let (Some(reads), Some(crate::value::Step::Key(k))) = (row_reads, steps.first())
        && k != "item"
        && !k.starts_with("item_")
        && !reads(k)
    {
        base.shift_remove(k);
    }
    let base = &*base;
    let mut n = 0usize;
    for (path, item) in hits {
        let at = format!("{}/{}", row.source_ref, path.trim_start_matches('$'));
        match pattern {
            None => {
                let mut m = base.clone();
                m.insert("item".to_string(), item);
                let mut node = Value::Map(m);
                crate::proto::apply_decode(item_decode, &mut node);
                emit(Row {
                    source_ref: at,
                    node,
                    key: row.key.clone(),
                    index: Some(n),
                })?;
                n += 1;
            }
            Some(re) => {
                let text = match &item {
                    Value::Text(t) => t.clone(),
                    Value::Bytes(b) | Value::Proto(crate::proto::Proto::Len { bytes: b, .. }) => {
                        match std::str::from_utf8(b) {
                            Ok(t) => t.to_string(),
                            Err(_) => continue,
                        }
                    }
                    _ => continue,
                };
                for caps in re.captures_iter(&text) {
                    let Some(whole) = caps.get(0) else { continue };
                    let mut m = base.clone();
                    m.insert("item".to_string(), Value::Text(whole.as_str().to_string()));
                    for name in re.capture_names().flatten() {
                        m.insert(
                            format!("item_{name}"),
                            caps.name(name)
                                .map_or(Value::Null, |c| Value::Text(c.as_str().to_string())),
                        );
                    }
                    let mut node = Value::Map(m);
                    crate::proto::apply_decode(item_decode, &mut node);
                    emit(Row {
                        source_ref: format!("{at}@{}", whole.start()),
                        node,
                        key: row.key.clone(),
                        index: Some(n),
                    })?;
                    n += 1;
                }
            }
        }
    }
    Ok(())
}

/// Can `from` (as in [`crate::value::lookup`]) reach the top-level key `key` of a row?
/// If in doubt, yes.
pub fn reads_key(from: &str, key: &str) -> bool {
    use crate::value::Step;
    match from {
        "$key" | "$index" => return false,
        "." => return true,
        _ => {}
    }
    if from == key {
        return true;
    }
    match crate::value::parse_path(from) {
        Ok(steps) => match steps.first() {
            Some(Step::Key(k)) => k == key,
            Some(Step::Index(_)) => false,
            Some(Step::AllItems | Step::AllValues) | None => true,
        },
        // No path: `lookup` finds at most the key with exactly that name.
        Err(_) => false,
    }
}

fn inner_for_kind(kind: SourceKind) -> Box<dyn Extractor> {
    match kind {
        SourceKind::Sqlite => Box::new(sqlite::SqliteExtractor),
        SourceKind::Plist => Box::new(plist::PlistExtractor),
        SourceKind::Json => Box::new(tree::JsonExtractor),
        SourceKind::Xml => Box::new(xml::XmlExtractor),
        SourceKind::Leveldb => Box::new(leveldb::LeveldbExtractor),
        SourceKind::File => Box::new(file::FileExtractor),
        SourceKind::Binary => Box::new(binary::BinaryExtractor),
        SourceKind::Segb => Box::new(segb::SegbExtractor),
        SourceKind::Text => Box::new(text::TextExtractor),
        SourceKind::Email => Box::new(email::EmailExtractor),
        SourceKind::Mdplist => Box::new(mdplist::MdplistExtractor),
        SourceKind::Ese => Box::new(ese::EseExtractor),
        SourceKind::Evtx => Box::new(evtx::EvtxExtractor),
        SourceKind::Registry => Box::new(registry::RegistryExtractor),
        SourceKind::Prefetch => Box::new(prefetch::PrefetchExtractor),
        SourceKind::Lnk => Box::new(lnk::LnkExtractor),
        SourceKind::Usnjrnl => Box::new(usnjrnl::UsnExtractor),
        SourceKind::Crypto => Box::new(crypto::CryptoExtractor),
        SourceKind::Shimcache => Box::new(shimcache::ShimcacheExtractor),
        SourceKind::Shellbags => Box::new(shellbags::ShellbagsExtractor),
        SourceKind::Crashdump => Box::new(crashdump::CrashdumpExtractor),
        SourceKind::ShellHistory => Box::new(shell_history::ShellHistoryExtractor),
        SourceKind::Fsevents => Box::new(fsevents::FseventsExtractor),
        SourceKind::Git => Box::new(git::GitExtractor),
        SourceKind::Export => Box::new(export::ExportExtractor),
        SourceKind::Table => Box::new(table::TableExtractor),
        SourceKind::Onenote => Box::new(onenote::OneNoteExtractor),
    }
}

/// Entries of the image whose path starts with `prefix` (e.g. `folder/`). `entries()` is sorted by
/// path, so they are adjacent: binary search instead of one pass over all
/// (millions of) entries per call.
pub(crate) fn entries_under<'a>(
    image: &'a dyn ImageSource,
    prefix: &'a str,
) -> impl Iterator<Item = &'a Entry> {
    let all = image.entries();
    let from = all.partition_point(|e| e.path.as_str() < prefix);
    all[from..]
        .iter()
        .take_while(move |e| e.path.starts_with(prefix))
}

/// Reads a file completely, with a size limit.
pub fn read_all(
    file: &mut dyn ReadSeek,
    kind: &'static str,
    size: u64,
) -> Result<Vec<u8>, ExtractError> {
    if size > MAX_IN_MEMORY {
        return Err(ExtractError::TooLarge {
            kind,
            size,
            limit: MAX_IN_MEMORY,
        });
    }
    let mut buf = Vec::with_capacity(size as usize);
    // The size from the file system can be wrong: never read more than the limit.
    std::io::Read::read_to_end(&mut std::io::Read::take(file, MAX_IN_MEMORY), &mut buf)?;
    Ok(buf)
}

/// Common completion of the tree sources: select the path and emit rows.
pub fn emit_selected(root: &Value, path: &str, emit: &mut Emit<'_>) -> Result<(), ExtractError> {
    let steps =
        crate::value::parse_path(path).map_err(|e| ExtractError::format("path", e.to_string()))?;
    for s in crate::value::select(root, &steps) {
        emit(Row {
            source_ref: s.path.clone(),
            node: s.value.clone(),
            key: s.key.clone(),
            index: s.index,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_keys_a_from_reads() {
        for (from, key, reads) in [
            ("items", "items", true),
            ("items[0].name", "items", true),
            ("$.items[*]", "items", true),
            ("item.name", "items", false),
            ("title", "items", false),
            ("a.b", "a.b", true),
            ("a.b", "a", true),
            ("$key", "items", false),
            ("$index", "items", false),
            (".", "items", true),
            ("*", "items", true),
            ("[*]", "items", true),
            ("$file.path", "items", false),
        ] {
            assert_eq!(reads_key(from, key), reads, "{from} / {key}");
        }
    }

    /// `records` over a large list: if the consumer does not read the list, it is missing from the
    /// individual rows (instead of n copies of n entries) – everything it reads is the same.
    #[test]
    fn records_do_not_copy_the_split_list_into_every_row() {
        let n = 20_000usize;
        let item = |i: usize| {
            let mut m = indexmap::IndexMap::new();
            m.insert("name".to_string(), Value::Text(format!("n{i}")));
            Value::Map(m)
        };
        let mut m = indexmap::IndexMap::new();
        m.insert("title".to_string(), Value::Text("t".into()));
        m.insert("items".to_string(), Value::List((0..n).map(item).collect()));
        m.insert("owner".to_string(), Value::Text("o".into()));
        let source = Row {
            source_ref: "$".into(),
            node: Value::Map(m),
            key: Some("k".into()),
            index: None,
        };
        let steps = crate::value::parse_path("$.items[*]").expect("path");
        let froms = ["title", "item.name", "owner", "$index", "$key", "nichts"];
        let split = |reads: Option<&dyn Fn(&str) -> bool>, source: Row| {
            let mut out = Vec::new();
            split_records(
                source,
                &steps,
                None,
                &indexmap::IndexMap::new(),
                reads,
                &mut |r| {
                    let seen: Vec<Option<Value>> = froms
                        .iter()
                        .map(|f| crate::value::lookup(&r.node, r.key.as_deref(), r.index, f))
                        .collect();
                    let has_list = matches!(&r.node, Value::Map(m) if m.contains_key("items"));
                    out.push((r.source_ref, seen, has_list));
                    Ok(())
                },
            )
            .expect("split");
            out
        };
        let reads = |key: &str| froms.iter().any(|f| reads_key(f, key));
        let t0 = std::time::Instant::now();
        let lean = split(Some(&reads), source.clone());
        let fast = t0.elapsed();
        assert_eq!(lean.len(), n);
        assert_eq!(lean[7].0, "$/.items[7]");
        assert!(lean.iter().all(|r| !r.2), "list is still in the rows");
        // Comparison with the complete path on a smaller list (that one is quadratic).
        let small = |source: &Row| {
            let mut s = source.clone();
            if let Value::Map(m) = &mut s.node
                && let Some(Value::List(l)) = m.get_mut("items")
            {
                l.truncate(300);
            }
            s
        };
        let full = split(None, small(&source));
        let lean_small = split(Some(&reads), small(&source));
        assert!(full.iter().all(|r| r.2));
        assert_eq!(
            full.iter().map(|r| (&r.0, &r.1)).collect::<Vec<_>>(),
            lean_small.iter().map(|r| (&r.0, &r.1)).collect::<Vec<_>>()
        );
        // If the consumer reads the list, it stays.
        let all = |_: &str| true;
        assert!(split(Some(&all), small(&source)).iter().all(|r| r.2));
        assert!(
            fast < std::time::Duration::from_secs(20),
            "{n} entries took {fast:?}"
        );
    }

    #[test]
    fn entries_under_a_prefix() {
        let dir = tempfile::tempdir().expect("dir");
        for p in ["a/x", "a/y/z", "a.txt", "ab/c", "b/z"] {
            let f = dir.path().join(p);
            std::fs::create_dir_all(f.parent().expect("parent")).expect("mkdir");
            std::fs::write(f, b"1").expect("write");
        }
        let img = flown6_image::open_image(dir.path()).expect("img");
        let under = |prefix: &str| -> Vec<String> {
            entries_under(img.as_ref(), prefix)
                .map(|e| e.path.clone())
                .collect()
        };
        assert_eq!(under("a/"), ["a/x", "a/y/z"]);
        assert_eq!(under("b/"), ["b/z"]);
        assert!(under("c/").is_empty());
        assert_eq!(under("").len(), 5);
    }
}
