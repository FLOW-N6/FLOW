//! Case file (`case.db`): schema, migrations, writer, generated views, FTS5, provenance,
//! media table with thumbnails, media store and the sidecar `case.notes.db`.
//!
//! The case file is written only by `flowN6 run` and never again afterwards; everything an
//! analyst adds (tags, notes, bookmarks, reports, settings) lives in the sidecar.

pub mod activity;
pub mod agent;
pub mod derived;
pub mod diag;
pub mod enrich;
pub mod fall;
pub mod filetype;
pub mod fold;
pub mod lists;
pub mod magic;
pub mod media_zip;
pub mod merge;
pub mod notes;
pub mod pdq;
pub mod recover;
pub mod relations;
pub mod search;
pub mod signature;
pub mod similarity;
pub mod store;
pub mod thumb;
pub mod vectors;
pub mod verification;
pub mod writer;

use rusqlite::Connection;
use std::path::Path;

pub use writer::{ArtifactRow, CaseWriter, MediaMatch, MediaRow, SourceFileRow, WriterOptions};

/// Current schema version of the case file.
pub const SCHEMA_VERSION: u32 = 12;

/// Forward migrations, numbered; index + 1 = version.
pub const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001_initial.sql"),
    include_str!("../migrations/002_hash_algos.sql"),
    include_str!("../migrations/003_description_files.sql"),
    include_str!("../migrations/004_record_keys.sql"),
    include_str!("../migrations/005_derived.sql"),
    include_str!("../migrations/006_deleted.sql"),
    include_str!("../migrations/007_perceptual.sql"),
    include_str!("../migrations/008_duplicates.sql"),
    include_str!("../migrations/009_video_frames.sql"),
    include_str!("../migrations/010_duplicate_groups.sql"),
    include_str!("../migrations/011_raw_values.sql"),
    include_str!("../migrations/012_file_times_local_fields.sql"),
];

/// First schema version with `artifacts.record_key`, `artifacts.time_raw` and the kind of
/// media match (`artifact_media.match_method`, `match_candidates`).
pub const RECORD_KEY_SCHEMA: u32 = 4;

/// First schema version with derived structures (ADR 0013, [`derived`]): conversations,
/// timeline events, map points, counters and time series.
pub const DERIVED_SCHEMA: u32 = 5;

/// First schema version with `description_stats.deleted` (counter of deleted records).
pub const DELETED_SCHEMA: u32 = 6;

/// First schema version with the similarity index `perceptual` (PDQ, ADR 0019).
pub const PERCEPTUAL_SCHEMA: u32 = 7;

/// First schema version with precomputed duplicates (`duplicates`, `description_stats.duplicates`).
pub const DUPLICATES_SCHEMA: u32 = 8;

/// First schema version with the filmstrip of the videos (`video_frames`).
pub const FILMSTRIP_SCHEMA: u32 = 9;

/// First schema version with duplicate groups (`dup_groups`, ADR 0072): files by content hash,
/// representative and rank per group.
pub const DUP_GROUPS_SCHEMA: u32 = 10;

/// First schema version with `artifacts.raw_values` (raw values of converted or mapped fields),
/// `artifacts.origin` (`wal`: content only in the SQLite WAL) and `source_files.local_times`
/// (file-system times in local time, zone unknown) (ADR 0088). Additive: older case files lack
/// the columns, readers check with [`has_column`].
pub const RAW_VALUES_SCHEMA: u32 = 11;

/// First schema version with `artifacts.local_times` (record fields in local time, zone
/// unknown), `artifacts.ts_field` (field of a fallback primary time), file times in milliseconds
/// (`source_files.<time>_ms`), NTFS `$FILE_NAME` times (`source_files.fn_<time>`) and
/// `source_files.hash_note`/`hashed_bytes` (unhashed or partly hashed files) (ADR 0088
/// addendum). Additive: readers check with [`has_column`].
pub const FILE_TIMES_SCHEMA: u32 = 12;

/// Does `table` (in schema `main`) have the column `column`? For optional columns of newer
/// schema versions in case files and case indexes built from older ones.
pub fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")
        .and_then(|mut st| st.exists([table, column]))
        .unwrap_or(false)
}

/// 32 random bytes from the operating system (secret of a redaction run, `flown6_engine::redact`).
/// No fallback: whoever needs them must not go on without.
pub fn os_random() -> std::io::Result<[u8; 32]> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(b)
}

/// Prefix of the `source_ref` of artifacts recovered from an earlier state of the source
/// (ADR 0016); they count as deleted (Q3 of the canonical data layer).
pub const RECOVERED_PREFIX: &str = "recovered:";

/// Is the artifact with this `source_ref` deleted (recovered)?
pub fn is_deleted(source_ref: &str) -> bool {
    source_ref.starts_with(RECOVERED_PREFIX)
}

/// Folder of the placeholders for source files whose row in the case file was lost through damage
/// (ADR 0065): the records read from such a file are kept, their file is
/// `[source file unknown]/<ID it had in the damaged case file>`. No path of the evidence.
pub const UNKNOWN_SOURCE_DIR: &str = "[source file unknown]";
/// `source_files.hash_note` of a placeholder.
pub const UNKNOWN_SOURCE_NOTE: &str =
    "source file unknown: its entry was lost through damage to the case file";

/// Is this row of `source_files` a placeholder for a lost one ([`UNKNOWN_SOURCE_DIR`], also below
/// the prefix of an exhibit)? Its size and hashes are unknown, not zero or empty. A placeholder
/// never has a hash; a hashed file of the evidence with such a path is none.
pub fn is_unknown_source(path: &str, sha256: &str) -> bool {
    sha256.is_empty()
        && path.rsplit_once('/').is_some_and(|(dir, _)| {
            dir.strip_suffix(UNKNOWN_SOURCE_DIR)
                .is_some_and(|before| before.is_empty() || before.ends_with('/'))
        })
}

/// Path of the placeholder for the lost source file `id` of `conn`; never one that exists there.
pub(crate) fn unknown_source_path(conn: &rusqlite::Connection, id: i64) -> Result<String> {
    let base = format!("{UNKNOWN_SOURCE_DIR}/{id}");
    let mut taken = conn.prepare_cached("SELECT 1 FROM source_files WHERE path = ?1")?;
    let mut path = base.clone();
    let mut n = 1u32;
    while taken.exists([&path])? {
        n += 1;
        path = format!("{base}.{n}");
    }
    Ok(path)
}

/// Stable key of an artifact (ADR 0012, Q1 of the canonical data layer): the first
/// 128 bits of SHA-256 over `buddler-record-key/1`, then description ID, path of the source file in the
/// image and `source_ref`, each prefixed with its length in bytes (u64, big-endian), as
/// 32 hex characters. The row ID is not included: it shifts with every re-run with a
/// different catalog. `web/src/adapter/recordkey.ts` computes the same for the HTML export.
pub fn record_key(description_id: &str, path: &str, source_ref: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"buddler-record-key/1");
    for part in [description_id, path, source_ref] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    flown6_catalog::hex(&h.finalize()[..16])
}

/// Key of the `n`-th artifact (from 1, in ID order) with the same [`record_key`]:
/// the first keeps it, further ones get `.2`, `.3`, …
pub fn record_key_nth(base: &str, n: u32) -> String {
    if n <= 1 {
        base.to_string()
    } else {
        format!("{base}.{n}")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CaseError {
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("not a FLOW case file: {0}")]
    NotACase(String),
    #[error("The case file has schema version {found}; this engine knows at most {known}")]
    TooNew { found: u32, known: u32 },
    #[error("{0}")]
    Other(String),
    /// Invalid input from a user (viewer: `400`).
    #[error("{0}")]
    Input(String),
    /// Stopped on request (e.g. a case index build cancelled by the user).
    #[error("Cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, CaseError>;

/// Schema objects (views, triggers, CHECK/DEFAULT expressions) of the file may only use harmless
/// functions and virtual tables (`PRAGMA trusted_schema = OFF`). Case files, fall indexes and
/// sidecars are passed on (portable case, ADR 0032) and are therefore only semi-trusted; FLOW's
/// own schema only uses built-in functions, FTS5 and functions registered as innocuous.
pub fn untrusted_schema(conn: &Connection) -> rusqlite::Result<()> {
    // Every case connection passes here: the folding tokenizer (opt-in full-text index) is
    // then known to this one and to all opened later.
    fold::register();
    let _ = fold::install(conn);
    conn.execute_batch("PRAGMA trusted_schema = OFF;")
}

/// Opens a case file read-only (viewer, exporter). Checks the schema version.
///
/// Older case files (before schema 4) get temporary views `artifacts` and `artifact_media`
/// with the same columns as schema 4 (see [`install_compat`]); readers thus need no
/// second path. The case file itself stays unchanged.
pub fn open_read_only(path: &Path) -> Result<Connection> {
    open_read_only_with(path, false)
}

/// Like [`open_read_only`]; `allow_newer`: also open a case file with a newer schema version
/// (viewer in restricted mode; newer schemas have so far only added things).
pub fn open_read_only_with(path: &Path, allow_newer: bool) -> Result<Connection> {
    let conn = open_plain_with(path, allow_newer)?;
    if schema_version(&conn)? < RECORD_KEY_SCHEMA {
        install_compat(&conn)?;
    }
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(conn)
}

/// Computes `record_key` for case files before schema 4 on read, with the same function and
/// the same numbering of equal keys as the writer. The temporary views hide the
/// tables of the same name (the `temp` schema takes precedence); `time_raw` and the media match
/// are NULL there. Temporary objects live only in the connection's memory.
fn install_compat(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    use std::collections::HashMap;
    // Equal inputs (description, source file, source_ref) are rare; only they need a
    // number. One pass on opening, afterwards only lookups.
    let mut nth: HashMap<i64, u32> = HashMap::new();
    {
        let mut st = conn.prepare(
            "SELECT group_concat(id) FROM main.artifacts GROUP BY description_id, source_file_id, source_ref HAVING count(*) > 1",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let ids: String = r.get(0)?;
            let mut ids: Vec<i64> = ids.split(',').filter_map(|x| x.parse().ok()).collect();
            ids.sort_unstable();
            for (i, id) in ids.into_iter().enumerate() {
                nth.insert(id, u32::try_from(i + 1).unwrap_or(u32::MAX));
            }
        }
    }
    conn.create_scalar_function(
        "flown6_record_key",
        4,
        // Innocuous: used in a temp view with `trusted_schema = OFF` ([`untrusted_schema`]).
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        move |ctx| {
            let id: i64 = ctx.get(0)?;
            let d: String = ctx.get(1)?;
            let p: Option<String> = ctx.get(2)?;
            let r: String = ctx.get(3)?;
            let base = record_key(&d, p.as_deref().unwrap_or(""), &r);
            Ok(record_key_nth(&base, nth.get(&id).copied().unwrap_or(1)))
        },
    )?;
    conn.execute_batch(
        "CREATE TEMP VIEW artifacts AS SELECT a.rowid AS rowid, a.*, \
           flown6_record_key(a.id, a.description_id, (SELECT s.path FROM main.source_files s WHERE s.id = a.source_file_id), a.source_ref) AS record_key, \
           NULL AS time_raw FROM main.artifacts a; \
         CREATE TEMP VIEW artifact_media AS SELECT m.rowid AS rowid, m.*, NULL AS match_method, NULL AS match_candidates FROM main.artifact_media m;",
    )?;
    Ok(())
}

/// `<path><suffix>` without a detour via text (paths need not be UTF-8).
pub(crate) fn with_suffix(p: &Path, suffix: &str) -> std::path::PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    std::path::PathBuf::from(s)
}

/// Does the table exist in the database `schema` (`main`, an attached name; a constant of the
/// caller, never user input)? For optional tables of older schemas.
pub(crate) fn table_exists(c: &Connection, schema: &str, table: &str) -> Result<bool> {
    use rusqlite::OptionalExtension;
    Ok(c.query_row(
        &format!("SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = ?1"),
        [table],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

/// Keys in `meta`: number of source files or media, counted while writing. The viewer shows
/// them without counting over millions of rows on open; if they are missing (older case files), it counts.
pub const META_SOURCE_FILES_COUNT: &str = "source_files_count";
pub const META_MEDIA_COUNT: &str = "media_count";

/// Writes [`META_SOURCE_FILES_COUNT`] and [`META_MEDIA_COUNT`] to `meta`.
pub fn store_table_counts(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "INSERT OR REPLACE INTO meta(key, value) SELECT '{META_SOURCE_FILES_COUNT}', count(*) FROM source_files; \
         INSERT OR REPLACE INTO meta(key, value) SELECT '{META_MEDIA_COUNT}', count(*) FROM media;"
    ))?;
    Ok(())
}

/// Checks whether `path` is a readable case file and returns its schema version.
pub fn check_case(path: &Path) -> Result<u32> {
    schema_version(&open_plain(path)?)
}

/// Like [`open_read_only`], but without compatibility views (content hash).
fn open_plain(path: &Path) -> Result<Connection> {
    open_plain_with(path, false)
}

fn open_plain_with(path: &Path, allow_newer: bool) -> Result<Connection> {
    if !path.is_file() {
        return Err(CaseError::NotACase(format!(
            "File not found: {}",
            path.display()
        )));
    }
    let conn = recover::open_raw(path)?.0;
    let v = schema_version(&conn)?;
    if v > SCHEMA_VERSION && !allow_newer {
        return Err(CaseError::TooNew {
            found: v,
            known: SCHEMA_VERSION,
        });
    }
    // Case index with its search indexes in files of their own (ADR 0083).
    search::attach(&conn, path);
    Ok(conn)
}

pub fn schema_version(conn: &Connection) -> Result<u32> {
    let v: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .map_err(|_| CaseError::NotACase("table meta or schema_version missing".into()))
        .ok();
    v.and_then(|s| s.parse().ok())
        .ok_or_else(|| CaseError::NotACase("schema_version missing".into()))
}

pub fn meta(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .ok()
}

/// Content hash of the case file without `meta.created_at` (determinism check, section 6).
/// Reads all tables in name order, rows by rowid, values typed.
pub fn content_hash(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let conn = open_plain(path)?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    let mut tables: Vec<String> = {
        let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        st.query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    // The optional content index (ADR 0067) is derived data, not content.
    tables.retain(|t| !t.starts_with("artifacts_fts_") && !t.starts_with(derived::CONTENT_INDEX));
    let mut h = Sha256::new();
    let schema: Vec<String> = {
        let mut st = conn.prepare(
            "SELECT coalesce(sql,'') FROM sqlite_master WHERE name NOT LIKE 'artifacts_trigram%' \
             ORDER BY type, name",
        )?;
        st.query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    for s in schema {
        h.update(s.as_bytes());
        h.update([0]);
    }
    for t in tables {
        if t == "artifacts_fts" {
            continue;
        }
        h.update(t.as_bytes());
        h.update([1]);
        let sql = if t == "meta" {
            "SELECT key, value FROM meta WHERE key NOT IN ('created_at', 'content_index_upto') \
             ORDER BY key"
                .to_string()
        } else {
            format!("SELECT * FROM \"{}\"", t.replace('"', "\"\""))
        };
        let mut st = conn.prepare(&sql)?;
        let n = st.column_count();
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            for i in 0..n {
                match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => h.update(*b"N"),
                    rusqlite::types::ValueRef::Integer(v) => {
                        h.update(*b"I");
                        h.update(v.to_le_bytes());
                    }
                    rusqlite::types::ValueRef::Real(v) => {
                        h.update(*b"R");
                        h.update(v.to_le_bytes());
                    }
                    rusqlite::types::ValueRef::Text(v) => {
                        h.update(*b"T");
                        h.update((v.len() as u64).to_le_bytes());
                        h.update(v);
                    }
                    rusqlite::types::ValueRef::Blob(v) => {
                        h.update(*b"B");
                        h.update((v.len() as u64).to_le_bytes());
                        h.update(v);
                    }
                }
            }
        }
    }
    Ok(flown6_catalog::hex(&h.finalize()))
}

/// SHA-256 of a file on the host.
pub fn file_sha256(path: &Path) -> Result<String> {
    file_sha256_until(path, &|| false)?.ok_or_else(|| CaseError::Other("cancelled".into()))
}

/// Like [`file_sha256`], but aborts (`None`) as soon as `stop` is true (the viewer hashes the
/// case file in the background and stops when the case is closed). Reading and hashing
/// overlap in two threads with 4 MiB blocks.
pub fn file_sha256_until(path: &Path, stop: &(dyn Fn() -> bool + Sync)) -> Result<Option<String>> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    const BLOCK: usize = 4 << 20;
    let mut f = std::fs::File::open(path)?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(2);
    let (back_tx, back_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::scope(|s| {
        let hasher = s.spawn(move || {
            let mut h = Sha256::new();
            for buf in rx {
                h.update(&buf);
                let _ = back_tx.send(buf);
            }
            h.finalize()
        });
        let mut read = || -> Result<bool> {
            loop {
                if stop() {
                    return Ok(false);
                }
                let mut buf = back_rx.try_recv().unwrap_or_else(|_| vec![0u8; BLOCK]);
                buf.resize(BLOCK, 0);
                let mut len = 0;
                while len < BLOCK {
                    let n = f.read(&mut buf[len..])?;
                    if n == 0 {
                        break;
                    }
                    len += n;
                }
                if len == 0 {
                    return Ok(true);
                }
                buf.truncate(len);
                if tx.send(buf).is_err() {
                    return Ok(false);
                }
                if len < BLOCK {
                    return Ok(true);
                }
            }
        };
        let done = read();
        drop(tx);
        let digest = hasher
            .join()
            .map_err(|_| CaseError::Other("hash thread crashed".into()))?;
        Ok(match done? {
            true => Some(flown6_catalog::hex(&digest)),
            false => None,
        })
    })
}

#[cfg(test)]
mod tests {
    /// A passed-on case file must not get functions of the application (registered by the
    /// viewer, not marked innocuous) called through its own views.
    #[test]
    fn case_views_cannot_call_application_functions() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("case.db");
        {
            let c = rusqlite::Connection::open(&path).expect("create");
            c.execute_batch(&format!(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT); \
                 INSERT INTO meta VALUES ('schema_version', '{}'); \
                 CREATE VIEW evil AS SELECT app_side_effect() AS x; \
                 CREATE VIEW fine AS SELECT lower('A') || length('ab') AS x;",
                super::SCHEMA_VERSION
            ))
            .expect("schema");
        }
        let conn = super::open_read_only(&path).expect("open");
        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = called.clone();
        conn.create_scalar_function(
            "app_side_effect",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            move |_| {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(1)
            },
        )
        .expect("fn");
        let direct: i64 = conn
            .query_row("SELECT app_side_effect()", [], |r| r.get(0))
            .expect("direct call is the application's own");
        assert_eq!(direct, 1);
        called.store(false, std::sync::atomic::Ordering::SeqCst);
        let err = conn
            .query_row("SELECT x FROM evil", [], |r| r.get::<_, i64>(0))
            .expect_err("view must not call it");
        assert!(err.to_string().contains("unsafe use"), "{err}");
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        let ok: String = conn
            .query_row("SELECT x FROM fine", [], |r| r.get(0))
            .expect("built-in functions stay usable");
        assert_eq!(ok, "a2");
    }

    #[test]
    fn record_key_is_fixed() {
        // The same expectation applies to web/src/adapter/recordkey.ts (HTML export of old case files).
        assert_eq!(
            super::record_key(
                "android/com.example.notes/notes",
                "data/data/ä/n1.db",
                "rowid:1"
            ),
            "569010ddde5c5cf9144618bcf66e20ce"
        );
        assert_eq!(super::record_key_nth("ab", 1), "ab");
        assert_eq!(super::record_key_nth("ab", 3), "ab.3");
    }
}
