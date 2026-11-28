//! Review carved files (ADR 0028) before the run: discard noise and assign carved
//! SQLite databases to their descriptions. Both happen before the jobs are
//! created; the run itself stays unchanged and thus independent of the thread count.
//!
//! # Noise ([`drop_noise`])
//!
//! Unallocated space mainly holds old copies of files that still exist (moved,
//! defragmented, rewritten files). A carved file (`carved` and
//! `carved-fragment`) therefore produces no artifacts if
//!
//! - it is empty or consists only of zeros, or
//! - its SHA-256 equals that of a non-carved file of the image (allocated or recovered via the
//!   metadata), or
//! - its SHA-256 equals that of another carved file: the first one stays – complete ones
//!   before fragments, then by path.
//!
//! Equal hashes imply equal size. Therefore only carved files whose size occurs a second time
//! are hashed, plus the non-carved files of exactly these sizes. The
//! hashes go into the run's hash store; no file is hashed twice.
//!
//! # Carved SQLite databases ([`sqlite_matches`])
//!
//! Descriptions find their files via `path_glob`; a carved database has no path.
//! For complete carved SQLite files (version `carved`, extension `db`) the schema decides.
//! A description runs on a carved database only if all of the following hold:
//!
//! 1. **It is eligible:** `source.kind: sqlite`, without `cipher` and without `attach`
//!    (a carved file has no key or neighbouring files), not skipped by the
//!    platform; if systems are detected, only descriptions of these platforms.
//! 2. **The structure matches:** a variant applies (`requires`) or the query can be
//!    compiled against the schema – the same check as "structure not covered".
//! 3. **The query is distinctive:** it reads (according to SQLite's own program) at least
//!    one table whose name is neither a commonplace name ([`GENERIC_TABLES`]) nor occurs in the
//!    query of an eligible description of another app.
//! 4. **The assignment is unambiguous:** all descriptions meeting 1–3 belong to
//!    the same app (platform and `app.package`). Otherwise the database is assigned to none.
//!
//! Once the app is established, its descriptions with the same `path_glob` as a
//! distinctive one also run (they mean the same file), provided their structure matches too (2).
//!
//! Rationale: tables like `messages` or `metadata` have the same name in many apps; a
//! query only on those would hit databases of foreign, even unknown apps. The catalog itself
//! shows which names several apps share (rule 3, e.g. all browsers of the same engine); the
//! fixed list covers names that also occur everywhere outside the catalog. Better no
//! assignment than a guessed one.
//!
//! Cost: the schema of every carved database is read once; only descriptions whose query
//! names a table name of the database are checked (index name →
//! descriptions).

use crate::extract::sqlite;
use crate::runner::EngineError;
use flown6_catalog::{Catalog, Loaded, Requires, SourceKind};
use flown6_image::{Entry, Hashes, ImageSource};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;

/// Carved file (complete or fragment)?
pub(crate) fn is_carved(e: &Entry) -> bool {
    matches!(
        e.deleted.as_deref(),
        Some(flown6_image::carve::STATE | flown6_image::carve::STATE_FRAGMENT)
    )
}

fn is_fragment(e: &Entry) -> bool {
    e.deleted.as_deref() == Some(flown6_image::carve::STATE_FRAGMENT)
}

/// Complete carved SQLite file?
pub(crate) fn is_carved_sqlite(e: &Entry) -> bool {
    e.deleted.as_deref() == Some(flown6_image::carve::STATE) && e.path.ends_with(".db")
}

/// Discarded carved files.
#[derive(Default)]
pub(crate) struct Noise<'i> {
    pub paths: HashSet<&'i str>,
    pub carved: usize,
    pub duplicates: u64,
    pub empty: u64,
}

/// Does the file consist only of zeros? Stops at the first other byte (carved files
/// start with their header, so hardly ever more than one block is read). Not readable: no –
/// the error then appears in the run.
fn all_zero(image: &dyn ImageSource, path: &str) -> bool {
    let Ok(mut f) = image.open(path) else {
        return false;
    };
    let mut buf = vec![0u8; 64 << 10];
    loop {
        match f.read(&mut buf) {
            Ok(0) => return true,
            Ok(n) if buf[..n].iter().any(|b| *b != 0) => return false,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// Determines the carved files that should produce no artifacts (rules see module docs).
/// `hash` returns the (cached) hash of a file. The result depends only on the
/// content of the files, not on the thread count.
pub(crate) fn drop_noise<'i>(
    image: &dyn ImageSource,
    entries: &'i [Entry],
    threads: usize,
    hash: &(dyn Fn(&Entry) -> Result<Hashes, String> + Sync),
    cancel: &(dyn Fn() -> Result<(), EngineError> + Sync),
) -> Result<Noise<'i>, EngineError> {
    let mut carved: Vec<&'i Entry> = entries.iter().filter(|e| is_carved(e)).collect();
    if carved.is_empty() {
        return Ok(Noise::default());
    }
    // Complete ones before fragments, then by path: the first file of a content stays.
    carved.sort_by(|a, b| (is_fragment(a), &a.path).cmp(&(is_fragment(b), &b.path)));

    let mut sizes: HashMap<u64, u32> = HashMap::new();
    for e in carved.iter().filter(|e| e.size > 0) {
        *sizes.entry(e.size).or_default() += 1;
    }
    // Non-carved files of the same size: only they can have the same hash.
    let peers: Vec<&Entry> = entries
        .iter()
        .filter(|e| !is_carved(e) && sizes.contains_key(&e.size))
        .collect();
    let peer_sizes: HashSet<u64> = peers.iter().map(|e| e.size).collect();
    let sha = |e: &&Entry| -> Result<Option<String>, EngineError> {
        cancel()?;
        Ok(hash(e).ok().map(|h| h.sha256))
    };
    let mut known: HashSet<String> = HashSet::new();
    for h in crate::par::map(&peers, threads, sha) {
        known.extend(h?);
    }
    // Per carved file: empty? and – if the size occurs more than once – the hash.
    let facts = crate::par::map(&carved, threads, |e| {
        cancel()?;
        if e.size == 0 || all_zero(image, &e.path) {
            return Ok::<_, EngineError>((true, None));
        }
        let shared = peer_sizes.contains(&e.size) || sizes.get(&e.size).is_some_and(|n| *n > 1);
        Ok((false, if shared { sha(e)? } else { None }))
    });
    let mut out = Noise {
        carved: carved.len(),
        ..Noise::default()
    };
    for (e, fact) in carved.iter().zip(facts) {
        match fact? {
            (true, _) => {
                out.empty += 1;
                out.paths.insert(e.path.as_str());
            }
            (false, Some(sha)) => {
                if !known.insert(sha) {
                    out.duplicates += 1;
                    out.paths.insert(e.path.as_str());
                }
            }
            // Unique size or not hashable: stays (a read error appears in the run).
            (false, None) => {}
        }
    }
    Ok(out)
}

/// Table names that are the same in many apps and therefore do not identify an app
/// (lower case). Added to this is what the catalog itself shows as shared (module docs, rule 3).
pub(crate) const GENERIC_TABLES: &[&str] = &[
    "account",
    "accounts",
    "android_metadata",
    "attachment",
    "attachments",
    "cache",
    "config",
    "configuration",
    "contact",
    "contacts",
    "data",
    "entries",
    "event",
    "events",
    "file",
    "files",
    "history",
    "info",
    "item",
    "items",
    "key_value",
    "keyvalue",
    "kv",
    "log",
    "logs",
    "message",
    "messages",
    "meta",
    "metadata",
    "preferences",
    "prefs",
    "properties",
    "property",
    "records",
    "room_master_table",
    "schema_version",
    "session",
    "sessions",
    "settings",
    "user",
    "users",
    "version",
    "versions",
];

/// Identifiers of a query in lower case: words and names in `"…"`, `` `…` ``, `[…]`;
/// without string literals and comments. Keywords and columns are included – that only makes the
/// check stricter.
fn identifiers(q: &str, out: &mut HashSet<String>) {
    let b = q.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = q[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
        } else if matches!(c, b'\'' | b'"' | b'`' | b'[') {
            let close = if c == b'[' { b']' } else { c };
            let start = i + 1;
            let mut j = start;
            while j < b.len() && b[j] != close {
                j += 1;
            }
            if c != b'\''
                && let Some(name) = q.get(start..j)
            {
                out.insert(name.to_lowercase());
            }
            i = j + 1;
        } else if word(c) {
            let start = i;
            while i < b.len() && word(b[i]) {
                i += 1;
            }
            if let Some(w) = q.get(start..i) {
                out.insert(w.to_lowercase());
            }
        } else {
            i += 1;
        }
    }
}

/// App of a description: platform and package.
fn app_of(d: &Loaded) -> (&'static str, &str) {
    (d.desc.platform.as_str(), d.desc.app.package.as_str())
}

/// What the assignment needs to know about the catalog, built once per run.
struct Index<'c> {
    /// Identifier → eligible descriptions whose queries name it.
    by_ident: HashMap<String, Vec<usize>>,
    /// Identifier → apps whose queries name it.
    owners: HashMap<String, BTreeSet<(&'static str, &'c str)>>,
}

impl<'c> Index<'c> {
    fn new(catalog: &'c Catalog, skips: &[bool], detected: &BTreeSet<&str>) -> Index<'c> {
        let mut by_ident: HashMap<String, Vec<usize>> = HashMap::new();
        let mut owners: HashMap<String, BTreeSet<(&'static str, &'c str)>> = HashMap::new();
        for (i, d) in catalog.descriptions.iter().enumerate() {
            let s = &d.desc.source;
            if s.kind != SourceKind::Sqlite
                || skips.get(i).copied().unwrap_or(false)
                || s.cipher.is_some()
                || !s.attach.is_empty()
                || !(detected.is_empty() || detected.contains(d.desc.platform.as_str()))
            {
                continue;
            }
            let mut ids = HashSet::new();
            for q in s
                .query
                .iter()
                .chain(s.variants.iter().filter_map(|v| v.query.as_ref()))
            {
                identifiers(q, &mut ids);
            }
            for v in &s.variants {
                if let Requires::Tables(t) = &v.requires {
                    ids.extend(t.keys().map(|k| k.to_lowercase()));
                }
            }
            for id in ids {
                owners.entry(id.clone()).or_default().insert(app_of(d));
                by_ident.entry(id).or_default().push(i);
            }
        }
        Index { by_ident, owners }
    }

    /// Does `table` identify the app `app` (rule 3)?
    fn distinctive(&self, table: &str, app: (&str, &str)) -> bool {
        !GENERIC_TABLES.contains(&table)
            && self
                .owners
                .get(table)
                .is_none_or(|o| o.iter().all(|x| *x == app))
    }
}

/// Maximum number of schema objects read from a carved database.
const MAX_SCHEMA_OBJECTS: usize = 5_000;

/// Does the description's query match the schema (rule 2)? Then the tables (lower case)
/// that SQLite opens for it: `OpenRead` in the compiled program, root page → table (also
/// via indexes and views).
fn tables_read(
    conn: &rusqlite::Connection,
    roots: &HashMap<i64, String>,
    d: &Loaded,
) -> Option<BTreeSet<String>> {
    let (query, _) = sqlite::select_query(conn, &d.desc.source).ok()?;
    flown6_catalog::sql::check_select_only(query).ok()?;
    let base = query.trim().trim_end_matches(';').trim();
    if !conn.prepare(base).ok()?.readonly() {
        return None;
    }
    let mut st = conn.prepare(&format!("EXPLAIN {base}")).ok()?;
    let ops = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .ok()?;
    let mut out = BTreeSet::new();
    for op in ops {
        let (opcode, _, root, db) = op.ok()?;
        // Only the main database (0); 1 is `temp`.
        if opcode == "OpenRead"
            && db == 0
            && let Some(t) = roots.get(&root)
        {
            out.insert(t.clone());
        }
    }
    Some(out)
}

/// Descriptions (index in the catalog, ascending) that run on the carved database `e`.
fn matches_for(
    image: &dyn ImageSource,
    catalog: &Catalog,
    index: &Index<'_>,
    e: &Entry,
) -> Vec<usize> {
    let Ok(dir) = tempfile::tempdir() else {
        return Vec::new();
    };
    let Ok(mut file) = image.open(&e.path) else {
        return Vec::new();
    };
    let Ok(conn) = sqlite::open_copy(image, &e.path, &mut *file, dir.path()) else {
        return Vec::new();
    };
    // Read the schema once: names (for the index) and root pages (for the tables read).
    let mut roots: HashMap<i64, String> = HashMap::new();
    let mut candidates: BTreeSet<usize> = BTreeSet::new();
    {
        let Ok(mut st) = conn.prepare(&format!(
            "SELECT name, tbl_name, rootpage FROM sqlite_master \
             WHERE name NOT LIKE 'sqlite_%' LIMIT {MAX_SCHEMA_OBJECTS}"
        )) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        }) else {
            return Vec::new();
        };
        for (name, table, root) in rows.flatten() {
            if let Some(root) = root.filter(|r| *r > 0) {
                roots.insert(root, table.to_lowercase());
            }
            if let Some(ds) = index.by_ident.get(&name.to_lowercase()) {
                candidates.extend(ds);
            }
        }
    }
    // Rules 2 and 3 per candidate.
    let mut fits: Vec<(usize, bool)> = Vec::new();
    for i in candidates {
        let Some(d) = catalog.descriptions.get(i) else {
            continue;
        };
        if let Some(tables) = tables_read(&conn, &roots, d) {
            let app = app_of(d);
            fits.push((i, tables.iter().any(|t| index.distinctive(t, app))));
        }
    }
    // Rule 4: exactly one app among the distinctive ones.
    let marked: Vec<&Loaded> = fits
        .iter()
        .filter(|(_, m)| *m)
        .filter_map(|(i, _)| catalog.descriptions.get(*i))
        .collect();
    let apps: BTreeSet<(&str, &str)> = marked.iter().map(|d| app_of(d)).collect();
    let (Some(app), 1) = (apps.first().copied(), apps.len()) else {
        return Vec::new();
    };
    let globs: HashSet<&str> = marked
        .iter()
        .map(|d| d.desc.source.path_glob.as_str())
        .collect();
    fits.into_iter()
        .filter(|(i, m)| {
            *m || catalog.descriptions.get(*i).is_some_and(|d| {
                app_of(d) == app && globs.contains(d.desc.source.path_glob.as_str())
            })
        })
        .map(|(i, _)| i)
        .collect()
}

/// Assigns carved SQLite databases to their descriptions (rules see module docs):
/// path of the database → indices of the descriptions. Databases without assignment are absent.
pub(crate) fn sqlite_matches<'i>(
    image: &dyn ImageSource,
    catalog: &Catalog,
    skips: &[bool],
    detected: &BTreeSet<&str>,
    dbs: &[&'i Entry],
    threads: usize,
    cancel: &(dyn Fn() -> Result<(), EngineError> + Sync),
) -> Result<BTreeMap<&'i str, Vec<usize>>, EngineError> {
    let mut out = BTreeMap::new();
    if dbs.is_empty() {
        return Ok(out);
    }
    let index = Index::new(catalog, skips, detected);
    if index.by_ident.is_empty() {
        return Ok(out);
    }
    let found = crate::par::map(dbs, threads, |e| {
        cancel()?;
        // A broken database must not end the run: then simply no assignment.
        Ok::<_, EngineError>(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                matches_for(image, catalog, &index, e)
            }))
            .unwrap_or_default(),
        )
    });
    for (e, m) in dbs.iter().zip(found) {
        let m = m?;
        if !m.is_empty() {
            out.insert(e.path.as_str(), m);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_skip_strings_and_comments() {
        let mut ids = HashSet::new();
        identifiers(
            "SELECT a.\"Body Text\", [x y] FROM ZMsg a -- note\n WHERE k = 'messages' /* users */",
            &mut ids,
        );
        for want in ["body text", "x y", "zmsg", "select", "a", "k"] {
            assert!(ids.contains(want), "{want}: {ids:?}");
        }
        for not in ["messages", "users", "note"] {
            assert!(!ids.contains(not), "{not}: {ids:?}");
        }
    }

    #[test]
    fn generic_tables_are_sorted_lowercase() {
        assert!(GENERIC_TABLES.windows(2).all(|w| w[0] < w[1]));
        assert!(GENERIC_TABLES.iter().all(|t| *t == t.to_lowercase()));
    }
}
