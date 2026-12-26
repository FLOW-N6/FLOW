//! Derived structures of schema 5 (ADR 0013), computed in [`crate::CaseWriter::finish`].
//!
//! Each table answers a question the viewer would otherwise have to compute over all artifacts
//! on every request. The SQL expressions are the same as in the viewer's live queries
//! (`flown6-query/src/query.rs`, `web/src/adapter/sql.ts`), so both paths give the same
//! results; for older case files without these tables the viewer computes live.
//!
//! Determinism: all rows are created in fixed order (sorted inserts, IDs by
//! description and field or thread), independent of thread count and timing.
//!
//! Counters per description and job as well as the hourly series of `artifacts.ts` are counted by the writer
//! already while inserting ([`Tally`]); everything that needs values from `data` reads here once per
//! description over the artifacts.

use crate::Result;
use flown6_catalog::Description;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Levels of the time series in `time_counts` (milliseconds): hour, day.
pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 86_400_000;

/// Indexes of the derived tables, created only after filling.
pub const INDEXES: [&str; 4] = [
    "events_field",
    "threads_last",
    "thread_messages_thread",
    "locations_t",
];

/// JSON path as in the generated views and in the viewer (`catalog::jpath`).
fn jpath(field: &str) -> String {
    format!("$.\"{}\"", field.replace('"', "\\\""))
}

/// Expression "milliseconds from a datetime text" of the timeline (like `query::events_union`).
const JULIAN_MS: &str =
    "CAST(round((julianday(json_extract(a.data, ?1)) - 2440587.5) * 86400000.0) AS INTEGER)";

#[derive(Default)]
struct DescTally {
    n: i64,
    timed: i64,
    errors: i64,
    deleted: i64,
    min_ts: Option<i64>,
    max_ts: Option<i64>,
    /// Hour (floor(ms / HOUR), ms = ts / 1000000 as in SQLite) → count
    hours: HashMap<i64, i64>,
}

#[derive(Clone, Copy)]
struct SegTally {
    n: i64,
    min_id: i64,
    max_id: i64,
}

/// Counters the writer keeps up to date for every artifact.
#[derive(Default)]
pub struct Tally {
    descs: HashMap<String, DescTally>,
    /// Description → source file → segment; nested so the hot path allocates no key per record.
    segments: BTreeMap<String, BTreeMap<i64, SegTally>>,
}

impl Tally {
    pub fn add(
        &mut self,
        description_id: &str,
        source_file_id: i64,
        id: i64,
        ts: Option<i64>,
        error: bool,
        deleted: bool,
    ) {
        let d = match self.descs.get_mut(description_id) {
            Some(d) => d,
            None => self.descs.entry(description_id.to_string()).or_default(),
        };
        d.n += 1;
        d.errors += i64::from(error);
        d.deleted += i64::from(deleted);
        if let Some(ts) = ts {
            d.timed += 1;
            d.min_ts = Some(d.min_ts.map_or(ts, |m| m.min(ts)));
            d.max_ts = Some(d.max_ts.map_or(ts, |m| m.max(ts)));
            // `ts / 1000000` rounds towards zero in SQLite (and Rust); the hour after that downwards.
            *d.hours
                .entry((ts / 1_000_000).div_euclid(HOUR))
                .or_default() += 1;
        }
        let per_file = match self.segments.get_mut(description_id) {
            Some(m) => m,
            None => self.segments.entry(description_id.to_string()).or_default(),
        };
        match per_file.get_mut(&source_file_id) {
            Some(s) => {
                s.n += 1;
                s.min_id = s.min_id.min(id);
                s.max_id = s.max_id.max(id);
            }
            None => {
                per_file.insert(
                    source_file_id,
                    SegTally {
                        n: 1,
                        min_id: id,
                        max_id: id,
                    },
                );
            }
        }
    }
}

/// Descriptions in the case file, by ID, without duplicates.
fn present<'a>(
    conn: &Connection,
    descriptions: &[&'a Description],
) -> Result<Vec<&'a Description>> {
    let ids: BTreeSet<String> = conn
        .prepare("SELECT id FROM descriptions")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut by_id: BTreeMap<&str, &'a Description> = BTreeMap::new();
    for d in descriptions {
        if ids.contains(&d.id) {
            by_id.entry(d.id.as_str()).or_insert(d);
        }
    }
    Ok(by_id.into_values().collect())
}

/// Page cache in KiB while indexes are built and sorted inserts run. SQLite sorts in runs of the
/// size of the page cache; with temporary files (`temp_store = FILE`) and `PRAGMA threads` each
/// run is sorted by a helper thread while the table is read on, and small runs fit the
/// processor's cache. Sorting in memory (`temp_store = MEMORY`) uses one thread whatever
/// `threads` says. Measured on 5 M records (docs/performance.md): the unique index on
/// `record_key` 27 s in memory, 12 s with 32 MiB runs on one thread, 4–5 s with 8 threads.
pub const SORT_RUN_KIB: u64 = 16_384;

/// Runs `f` (index builds, sorted inserts) with sort runs of [`SORT_RUN_KIB`]; afterwards the
/// page cache has its size again. Does nothing special when the connection sorts in memory.
///
/// An open transaction is committed first and a new one begun (only called while a file is
/// being finished, where nothing is rolled back any more): the commit writes the changed pages
/// in file order, whereas shrinking the page cache while it holds them writes them out one by
/// one in no order (half a minute on a USB drive).
pub(crate) fn with_sort_runs<T>(conn: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let in_memory: i64 = conn.query_row("PRAGMA temp_store", [], |r| r.get(0))?;
    if in_memory == 2 {
        return f();
    }
    let cache: i64 = conn.query_row("PRAGMA cache_size", [], |r| r.get(0))?;
    if !conn.is_autocommit() {
        conn.execute_batch("COMMIT; BEGIN;")?;
    }
    conn.execute_batch(&format!("PRAGMA cache_size = -{SORT_RUN_KIB};"))?;
    let r = f();
    conn.execute_batch(&format!("PRAGMA cache_size = {cache};"))?;
    r
}

/// Did SQLite run out of room (database, journal or temporary files) or fail to create a file?
pub(crate) fn storage_full(e: &crate::CaseError) -> bool {
    use rusqlite::ErrorCode;
    matches!(
        e,
        crate::CaseError::Sql(rusqlite::Error::SqliteFailure(f, _))
            if matches!(f.code, ErrorCode::DiskFull | ErrorCode::CannotOpen | ErrorCode::SystemIoFailure)
    )
}

/// Step log with `FLOWN6_TIMING` set: duration of each step of a build on stderr (measurements;
/// see docs/performance.md).
pub(crate) struct Steps {
    on: bool,
    at: std::time::Instant,
}

impl Steps {
    pub(crate) fn new() -> Steps {
        Steps {
            on: std::env::var_os("FLOWN6_TIMING").is_some(),
            at: std::time::Instant::now(),
        }
    }

    /// The step `name` is done: print its duration and start the next one.
    pub(crate) fn done(&mut self, name: &str) {
        if self.on {
            // Developer timing (FLOWN6_TIMING): terminal only.
            flown6_log::say(&format!(
                "[timing] {name}: {:.2} s",
                self.at.elapsed().as_secs_f64()
            ));
        }
        self.at = std::time::Instant::now();
    }
}

/// Fills all derived tables. Expects the indexes on `artifacts` and `artifact_media`.
pub fn build(conn: &Connection, descriptions: &[&Description], tally: &Tally) -> Result<()> {
    let mut steps = Steps::new();
    let descs = present(conn, descriptions)?;
    stats(conn, tally)?;
    steps.done("derived: stats");
    let files: Vec<String> = file_ranks(&descs).into_iter().map(|(id, _)| id).collect();
    duplicates(conn, &files)?;
    steps.done("derived: duplicates");
    events(conn, &descs)?;
    steps.done("derived: events");
    time_counts(conn, tally)?;
    steps.done("derived: time_counts");
    threads(conn, &descs)?;
    steps.done("derived: threads");
    locations(conn, &descs)?;
    steps.done("derived: locations");
    media_sets(conn, "main", "", None, None)?;
    steps.done("derived: media_sets");
    let ranked = file_ranks(&descs);
    file_once(conn, "main", &ranked, 0, None)?;
    steps.done("derived: file_once");
    conn.execute_batch(MEDIA_FILES_INDEX)?;
    path_ranks(conn)?;
    steps.done("derived: media_files index, path_ranks");
    Ok(())
}

/// Table `path_ranks`: per source file its rank in the order
/// `(path IS NULL OR path = ''), path COLLATE NOCASE`, from 0, equal paths (ignoring ASCII case)
/// with equal rank; `meta.path_empty_from` is the first rank of an empty path. The viewer sorts by
/// path with it without sorting all paths itself (seconds to a minute with millions of files on
/// a slow drive). Optional: without the table the viewer computes the order itself.
pub const PATH_RANKS_DDL: &str =
    "CREATE TABLE IF NOT EXISTS path_ranks (id INTEGER PRIMARY KEY, rank INTEGER NOT NULL)";
pub const META_PATH_EMPTY_FROM: &str = "path_empty_from";

/// Computes `path_ranks` (anew) from `source_files`.
pub fn path_ranks(conn: &Connection) -> Result<()> {
    conn.execute_batch(PATH_RANKS_DDL)?;
    conn.execute_batch(&format!(
        "DELETE FROM path_ranks; \
         INSERT INTO path_ranks(id, rank) \
         SELECT id, dense_rank() OVER (ORDER BY (path IS NULL OR path = ''), path COLLATE NOCASE) - 1 \
         FROM source_files; \
         INSERT OR REPLACE INTO meta(key, value) \
         SELECT '{META_PATH_EMPTY_FROM}', coalesce(min(r.rank), -1) FROM path_ranks r \
         JOIN source_files s ON s.id = r.id WHERE s.path IS NULL OR s.path = '';"
    ))?;
    Ok(())
}

/// Optional content index (ADR 0067): trigrams of the record data, so that the content filter
/// ("contains", `f.summary`) reads only the candidate records instead of all record data. It
/// costs disk space (roughly the size of the data again) and build time, so by default it is
/// built only for large cases ([`content_index_wanted`]). `detail=none` keeps it small; the
/// viewer checks every candidate with the same `LIKE` as without the index.
pub const CONTENT_INDEX: &str = "artifacts_trigram";
pub const CONTENT_INDEX_DDL: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS artifacts_trigram USING fts5(\
     data, content='artifacts', content_rowid='id', tokenize='trigram', detail='none')";
/// Highest record ID already in the content index; equal to `max(artifacts.id)`: complete.
pub const META_CONTENT_INDEX: &str = "content_index_upto";

/// From this many records on the content index is built unless switched off: without it the
/// content filter reads all record data (over a second per call with a few million records).
pub const CONTENT_INDEX_AUTO_MIN: i64 = 1_000_000;

/// Is the content index wanted? `setting`: explicitly on or off; `None` (the default) = on from
/// [`CONTENT_INDEX_AUTO_MIN`] records.
pub fn content_index_wanted(setting: Option<bool>, records: i64) -> bool {
    setting.unwrap_or(records >= CONTENT_INDEX_AUTO_MIN)
}

/// Number of records for [`content_index_wanted`]: the highest record ID (records are numbered
/// from 1 without gaps when written; costs no scan).
pub fn record_count(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
            r.get(0)
        })?,
    )
}

/// State of the content index: `None` without the table, otherwise (records indexed up to ID,
/// highest record ID). A case index keeps it in a file of its own ([`crate::search`]); that file
/// is attached here if it was built after the connection was opened.
pub fn content_index_state(conn: &Connection) -> Result<Option<(i64, i64)>> {
    let has: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name = ?1",
        [CONTENT_INDEX],
        |r| r.get(0),
    )?;
    if has == 0 {
        let Some(upto) = crate::search::content_upto(conn) else {
            return Ok(None);
        };
        let max: i64 = conn.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
            r.get(0)
        })?;
        return Ok(Some((upto, max)));
    }
    let upto: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [META_CONTENT_INDEX],
            |r| r.get(0),
        )
        .optional()?;
    let max: i64 = conn.query_row("SELECT coalesce(max(id), 0) FROM artifacts", [], |r| {
        r.get(0)
    })?;
    Ok(Some((upto.and_then(|v| v.parse().ok()).unwrap_or(0), max)))
}

/// The content index is there and covers all records.
pub fn content_index_complete(conn: &Connection) -> bool {
    matches!(content_index_state(conn), Ok(Some((upto, max))) if upto >= max)
}

/// Creates the content index or adds the records not yet in it, in chunks of `chunk` records,
/// each in its own transaction (`chunk` 0: one statement without its own transaction, for a
/// build inside a transaction or without a journal). Resumes where a cancelled build stopped.
/// `progress(done, total)` after every chunk; `stop` cancels between chunks. Returns whether
/// records were added.
pub fn content_index(
    conn: &Connection,
    chunk: i64,
    progress: &mut dyn FnMut(i64, i64),
    stop: &dyn Fn() -> bool,
) -> Result<bool> {
    conn.execute_batch(CONTENT_INDEX_DDL)?;
    // Large buffer, merging while building: fewer, larger segments (the filter reads all
    // segments of the trigrams it looks up).
    conn.execute_batch(
        "INSERT INTO artifacts_trigram(artifacts_trigram, rank) VALUES ('hashsize', 67108864);",
    )?;
    let Some((mut upto, max)) = content_index_state(conn)? else {
        return Ok(false);
    };
    let start = upto;
    let total = (max - start).max(0);
    while upto < max && !stop() {
        let to = if chunk > 0 {
            (upto + chunk).min(max)
        } else {
            max
        };
        if chunk > 0 {
            conn.execute_batch("BEGIN IMMEDIATE")?;
        }
        let r = conn
            .execute(
                "INSERT INTO artifacts_trigram(rowid, data) \
                 SELECT id, data FROM artifacts WHERE id > ?1 AND id <= ?2",
                [upto, to],
            )
            .and_then(|_| {
                conn.execute(
                    "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
                    params![META_CONTENT_INDEX, to.to_string()],
                )
            });
        if let Err(e) = r {
            if chunk > 0 {
                let _ = conn.execute_batch("ROLLBACK");
            }
            return Err(e.into());
        }
        if chunk > 0 {
            conn.execute_batch("COMMIT")?;
        }
        upto = to;
        progress(upto - start, total);
    }
    Ok(upto > start)
}

/// Removes the content index (the option was switched off). Returns whether there was one.
pub fn drop_content_index(conn: &Connection) -> Result<bool> {
    let had = content_index_state(conn)?.is_some();
    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS {CONTENT_INDEX}; DELETE FROM meta WHERE key = '{META_CONTENT_INDEX}';"
    ))?;
    Ok(had)
}

/// Media that are a whole source file (the viewer's file view): the index covers the query
/// without reading the rows of `media` (with preview images). Optional.
pub const MEDIA_FILES_INDEX: &str = "CREATE INDEX IF NOT EXISTS media_files ON media(source_file_id, sha256) \
     WHERE source_file_id IS NOT NULL AND offset IS NULL;";

/// Descriptions with a rank for "Each file once" ([`Description::file_rank`]), by ID.
pub fn file_ranks(descs: &[&Description]) -> Vec<(String, u8)> {
    let mut v: Vec<(String, u8)> = descs
        .iter()
        .filter_map(|d| d.file_rank().map(|r| (d.id.clone(), r)))
        .collect();
    v.sort();
    v.dedup_by(|a, b| a.0 == b.0);
    v
}

/// Table `file_once`: records that "Each file once" hides without further filters, because
/// a preferred view of the same file (same source file and `source_ref`, smaller rank, then
/// smaller ID) shows them. `mask` bit 1: without, bit 2: with "Merge duplicates" (then only
/// views that are not duplicates count), `t` the time of the record in ms (histogram without
/// access to `artifacts`). With it the viewer checks one key per row instead of
/// a subquery over all views (pages deep in the default list: minutes → seconds).
/// Optional: if it is missing (older case files), the viewer computes live. Same rule as
/// `query::file_once` in the viewer; empty if fewer than two descriptions have a rank (then
/// the viewer merges nothing).
pub const FILE_ONCE_DDL: &str = "CREATE TABLE IF NOT EXISTS file_once (\
     artifact_id INTEGER PRIMARY KEY, mask INTEGER NOT NULL, t INTEGER);";

/// Computes `file_once` from the tables of the schema `schema` (`main` or an attached
/// case file, duplicates from its `duplicates`) and writes the IDs shifted by `offset` to
/// `main.file_once`; with `ids` only for records in this ID range (before the shift).
pub fn file_once(
    conn: &Connection,
    schema: &str,
    ranked: &[(String, u8)],
    offset: i64,
    ids: Option<(i64, i64)>,
) -> Result<()> {
    conn.execute_batch(FILE_ONCE_DDL)?;
    if ranked.len() < 2 {
        return Ok(());
    }
    let (lo, hi) = ids.unwrap_or((i64::MIN, i64::MAX));
    let mut rank = String::from("(CASE a.description_id");
    let mut list = vec![];
    for (id, r) in ranked {
        let q = id.replace('\'', "''");
        rank.push_str(&format!(" WHEN '{q}' THEN {r}"));
        list.push(format!("'{q}'"));
    }
    rank.push_str(" END)");
    let list = list.join(",");
    conn.execute(
        &format!(
            "INSERT INTO main.file_once(artifact_id, mask, t) \
             SELECT id + ?3, (n0 > 1) | (coalesce(n1 > 1, 0) << 1), t FROM ( \
               SELECT id, t, \
                 row_number() OVER (PARTITION BY sf, ref ORDER BY rk, id) AS n0, \
                 CASE WHEN dup THEN NULL ELSE \
                   row_number() OVER (PARTITION BY sf, ref, dup ORDER BY rk, id) END AS n1 \
               FROM (SELECT a.id AS id, a.ts / 1000000 AS t, a.source_file_id AS sf, a.source_ref AS ref, {rank} AS rk, \
                       EXISTS (SELECT 1 FROM {schema}.duplicates u WHERE u.artifact_id = a.id) AS dup \
                     FROM {schema}.artifacts a \
                     WHERE a.description_id IN ({list}) AND a.id BETWEEN ?1 AND ?2)) \
             WHERE n0 > 1 OR n1 > 1 ORDER BY 1"
        ),
        params![lo, hi, offset],
    )?;
    Ok(())
}

/// Table `media_sets`: per source (exhibit prefix in the case index, otherwise empty), description and
/// duplicate flag (`dup`, table `duplicates`) the number of records with linked
/// media, grouped by the set of their MIME types (JSON array, sorted, without duplicates; `""` for
/// a medium without a MIME type, empty for links without a media row). From it the viewer counts the
/// file types of "Media" and "Documents" without filters (also with "Merge duplicates") without
/// going over all links. Optional: if it is missing (older case files), it counts live.
pub const MEDIA_SETS_DDL: &str = "CREATE TABLE IF NOT EXISTS media_sets (\
     source TEXT NOT NULL, description_id TEXT NOT NULL, dup INTEGER NOT NULL, mimes TEXT NOT NULL, \
     n INTEGER NOT NULL, PRIMARY KEY (source, description_id, dup, mimes)) WITHOUT ROWID;";

/// Computes `media_sets` from the tables of the schema `schema` (`main` or an attached
/// case file) and writes them with the source `source` to `main.media_sets`; with `ids` only for
/// the records in this ID range (one exhibit in the case index). `dup_offset`: the duplicates
/// are already in `main.duplicates`, shifted by this amount (exhibit while building the
/// case index); otherwise in `<schema>.duplicates`.
pub fn media_sets(
    conn: &Connection,
    schema: &str,
    source: &str,
    ids: Option<(i64, i64)>,
    dup_offset: Option<i64>,
) -> Result<()> {
    conn.execute_batch(MEDIA_SETS_DDL)?;
    let (lo, hi) = ids.unwrap_or((i64::MIN, i64::MAX));
    let dup = match dup_offset {
        Some(off) => format!(
            "EXISTS (SELECT 1 FROM main.duplicates u WHERE u.artifact_id = x.artifact_id + {off})"
        ),
        None => format!(
            "EXISTS (SELECT 1 FROM {schema}.duplicates u WHERE u.artifact_id = x.artifact_id)"
        ),
    };
    conn.execute(
        &format!(
            "INSERT INTO main.media_sets(source, description_id, dup, mimes, n) \
             SELECT ?1, a.description_id, {dup}, x.mimes, count(*) FROM \
               (SELECT artifact_id, json_group_array(mime) FILTER (WHERE mime IS NOT NULL) AS mimes FROM \
                  (SELECT DISTINCT kam.artifact_id, \
                     CASE WHEN km.sha256 IS NULL THEN NULL ELSE coalesce(km.mime, '') END AS mime \
                   FROM {schema}.artifact_media kam LEFT JOIN {schema}.media km ON km.sha256 = kam.media_sha256 \
                   WHERE kam.artifact_id BETWEEN ?2 AND ?3 ORDER BY 1, 2) \
                GROUP BY 1) x \
             CROSS JOIN {schema}.artifacts a ON a.id = x.artifact_id \
             GROUP BY 2, 3, 4 ORDER BY 2, 3, 4"
        ),
        params![source, lo, hi],
    )?;
    Ok(())
}

/// Keeps the records of a salvaged case file (ADR 0065) whose source file row is lost: every
/// lost file gets one marked placeholder row under its old ID ([`crate::UNKNOWN_SOURCE_DIR`]),
/// without hashes and times. References stay valid, records of one file stay together and those
/// of different files apart. Media lose their reference to a lost file (their content cannot be
/// read from it any more). Returns the number of records kept this way.
pub fn keep_without_source(conn: &Connection) -> Result<usize> {
    conn.execute_batch(
        "UPDATE media SET source_file_id = NULL WHERE source_file_id NOT IN (SELECT id FROM source_files);",
    )?;
    let lost: Vec<(i64, i64)> = conn
        .prepare(
            "SELECT source_file_id, count(*) FROM artifacts \
             WHERE typeof(source_file_id) = 'integer' \
               AND source_file_id NOT IN (SELECT id FROM source_files) GROUP BY 1 ORDER BY 1",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    if lost.is_empty() {
        return Ok(0);
    }
    // `hash_note` exists from schema 12 on; before that the path alone marks the row.
    let mut add = conn.prepare(if crate::has_column(conn, "source_files", "hash_note") {
        "INSERT INTO source_files(id, path, size, sha256, md5, hash_note) VALUES (?1, ?2, 0, '', '', ?3)"
    } else {
        "INSERT INTO source_files(id, path, size, sha256, md5) SELECT ?1, ?2, 0, '', '' WHERE ?3 = ?3"
    })?;
    let mut records = 0;
    for (id, n) in lost {
        let path = crate::unknown_source_path(conn, id)?;
        add.execute(params![id, path, crate::UNKNOWN_SOURCE_NOTE])?;
        records += usize::try_from(n).unwrap_or(0);
    }
    // The stored path order still has the lost files at their old places.
    if crate::table_exists(conn, "main", "path_ranks")? {
        path_ranks(conn)?;
    }
    Ok(records)
}

/// Makes a salvaged case file (ADR 0065) consistent in itself: keep records whose source file is
/// lost under a placeholder ([`keep_without_source`]), remove other references to lost rows, then
/// recompute counters, sections, events, time series, conversations, places and duplicates from
/// the salvaged records. From schema 8 (duplicates); before that only the references. Returns
/// what was kept without its source file and what was removed because the row it belongs to is
/// lost: readable data that the salvaged copy no longer has, so the caller must report it.
pub fn rebuild_after_salvage(conn: &Connection) -> Result<Orphans> {
    let has = |t: &str| crate::table_exists(conn, "main", t);
    conn.execute_batch("BEGIN")?;
    let orphans = Orphans {
        records: conn.execute(
            "DELETE FROM artifacts WHERE typeof(source_file_id) != 'integer' \
               OR description_id NOT IN (SELECT id FROM descriptions)",
            [],
        )?,
        without_source: keep_without_source(conn)?,
        media_links: conn.execute(
            "DELETE FROM artifact_media WHERE artifact_id NOT IN (SELECT id FROM artifacts) \
               OR media_sha256 NOT IN (SELECT sha256 FROM media)",
            [],
        )?,
    };
    if has("description_files")? {
        conn.execute_batch(
            "DELETE FROM description_files WHERE description_id NOT IN (SELECT id FROM descriptions) \
               OR source_file_id NOT IN (SELECT id FROM source_files);",
        )?;
    }
    for t in ["perceptual", "video_frames"] {
        if has(t)? {
            conn.execute_batch(&format!(
                "DELETE FROM {t} WHERE sha256 NOT IN (SELECT sha256 FROM media);"
            ))?;
        }
    }
    let full = crate::schema_version(conn).is_ok_and(|v| v >= crate::DUPLICATES_SCHEMA);
    if full {
        conn.execute_batch(
            "DELETE FROM segments; DELETE FROM description_stats; DELETE FROM event_fields; \
             DELETE FROM events; DELETE FROM time_counts; DELETE FROM threads; \
             DELETE FROM thread_messages; DELETE FROM thread_participants; DELETE FROM locations; \
             DELETE FROM duplicates;",
        )?;
        for t in ["media_sets", "file_once", "dup_groups"] {
            if has(t)? {
                conn.execute_batch(&format!("DELETE FROM {t};"))?;
            }
        }
        let mut tally = Tally::default();
        {
            let mut st = conn.prepare(
                "SELECT id, description_id, source_file_id, ts, error IS NOT NULL, source_ref FROM artifacts ORDER BY id",
            )?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let d: String = r.get(1)?;
                let source_ref: String = r.get(5)?;
                tally.add(
                    &d,
                    r.get(2)?,
                    r.get(0)?,
                    r.get(3)?,
                    r.get(4)?,
                    crate::is_deleted(&source_ref),
                );
            }
        }
        let parsed: Vec<Description> = conn
            .prepare("SELECT yaml FROM descriptions ORDER BY id")?
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(|y| y.ok().and_then(|y| flown6_catalog::parse_yaml(&y).ok()))
            .collect();
        let refs: Vec<&Description> = parsed.iter().collect();
        build(conn, &refs, &tally)?;
    } else {
        // Older case files: only the references to lost records.
        conn.execute_batch(
            "DELETE FROM events WHERE artifact_id NOT IN (SELECT id FROM artifacts); \
             DELETE FROM thread_messages WHERE artifact_id NOT IN (SELECT id FROM artifacts); \
             DELETE FROM locations WHERE artifact_id NOT IN (SELECT id FROM artifacts);",
        )?;
    }
    conn.execute_batch("COMMIT")?;
    Ok(orphans)
}

/// Readable rows whose counterpart is lost ([`rebuild_after_salvage`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Orphans {
    /// Kept: records whose source file is lost ([`keep_without_source`]).
    pub without_source: usize,
    /// Removed: records whose description is lost, or whose reference to a source file is unusable.
    pub records: usize,
    /// Removed: links between records and media of which one side is lost.
    pub media_links: usize,
}

impl Orphans {
    pub fn is_empty(&self) -> bool {
        self.without_source == 0 && self.records == 0 && self.media_links == 0
    }
}

fn stats(conn: &Connection, tally: &Tally) -> Result<()> {
    let mut seg = conn.prepare(
        "INSERT INTO segments(description_id, source_file_id, n, min_id, max_id) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (d, files) in &tally.segments {
        for (f, s) in files {
            seg.execute(params![d, f, s.n, s.min_id, s.max_id])?;
        }
    }
    let ids: Vec<String> = conn
        .prepare("SELECT id FROM descriptions ORDER BY id")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut add = conn.prepare(
        "INSERT INTO description_stats(description_id, n, timed, errors, deleted, min_ts, max_ts) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let empty = DescTally::default();
    for id in ids {
        let t = tally.descs.get(&id).unwrap_or(&empty);
        add.execute(params![
            id, t.n, t.timed, t.errors, t.deleted, t.min_ts, t.max_ts
        ])?;
    }
    Ok(())
}

/// Expression "remains" per (description, `data`): a non-deleted one before a recovered one,
/// otherwise the smallest ID. Same rule as `query::DEDUPE_LIVE` in the viewer.
pub const DEDUPE_KEEP: &str =
    "min((substr(source_ref, 1, 10) = 'recovered:') * 1000000000000 + id) % 1000000000000";

/// Duplicates (schema 8): all records except the representative of their group. From schema 10
/// the groups of [`dup_groups`] (files by content hash, other records by identical content);
/// before that per description and identical content.
/// `NOT INDEXED`: the grouping needs `data` of every row; via `artifacts_desc_ts` SQLite would read
/// the table in time order (random accesses across the whole file) instead of once sequentially.
pub fn duplicates(conn: &Connection, files: &[String]) -> Result<()> {
    if has_dup_groups(conn, "main")? {
        dup_groups(conn, "main", files, 0, None)?;
        conn.execute_batch(
            "INSERT INTO duplicates(artifact_id) SELECT artifact_id FROM dup_groups WHERE ord > 0 ORDER BY 1;",
        )?;
    } else {
        conn.execute_batch(&format!(
            "INSERT INTO duplicates(artifact_id) \
               SELECT id FROM artifacts EXCEPT \
               SELECT {DEDUPE_KEEP} FROM artifacts NOT INDEXED GROUP BY description_id, data \
               ORDER BY 1;"
        ))?;
    }
    conn.execute_batch(
        "UPDATE description_stats AS m SET duplicates = x.n, duplicates_deleted = x.del FROM \
           (SELECT a.description_id AS d, count(*) AS n, \
              total(substr(a.source_ref, 1, 10) = 'recovered:') AS del \
            FROM duplicates u JOIN artifacts a ON a.id = u.artifact_id GROUP BY 1) AS x \
         WHERE m.description_id = x.d;",
    )?;
    Ok(())
}

/// Does the schema `schema` have the table `dup_groups` (schema 10)?
pub fn has_dup_groups(conn: &Connection, schema: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT 1 FROM {schema}.sqlite_master WHERE type = 'table' AND name = 'dup_groups'"
            ),
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Rank of the origin of a record in its duplicate group (ADR 0072), from the path of its source
/// file and its `source_ref`: 0 regular, 1 shadow copy or earlier state, 2 cache or temporary
/// folder, 3 deleted, 4 carved or source file unknown. Only used here (the viewer reads the
/// stored rank `dup_groups.ord`).
fn origin_rank(source_ref: &str, path: Option<&str>) -> u8 {
    if source_ref.starts_with("recovered:file-carved:")
        || source_ref.starts_with("recovered:file-carved-fragment:")
    {
        return 4;
    }
    path.map_or(0, path_origin_rank)
}

/// The part of [`origin_rank`] that depends only on the path of the source file.
fn path_origin_rank(path: &str) -> u8 {
    const CACHES: [&str; 12] = [
        "/cache/",
        "/caches/",
        "/cache2/",
        "/inetcache/",
        "/temporary internet files/",
        "/code cache/",
        "/gpucache/",
        "/cachestorage/",
        "/temp/",
        "/tmp/",
        "/.thumbnails/",
        "/thumbnails/",
    ];
    // Only as a whole path segment: a real folder of that name is written `[[deleted]]`, and
    // `x[deleted]` is an ordinary name.
    let below = |dir: &str| {
        path.starts_with(dir)
            || path
                .match_indices(dir)
                .any(|(i, _)| path.as_bytes()[..i].last() == Some(&b'/'))
    };
    // The origin of a lost source file is unknown: a copy with a known one represents the group.
    if below("[deleted]/carved/")
        || below("[carved]/")
        || below(&format!("{}/", crate::UNKNOWN_SOURCE_DIR))
    {
        return 4;
    }
    if below("[deleted]/vss-") || below("[deleted]/session-") {
        return 1;
    }
    if below("[deleted]/") {
        return 3;
    }
    // ASCII lower case only, like SQLite's `lower()`.
    let lower = format!("/{}", path.to_ascii_lowercase());
    if CACHES.iter().any(|c| lower.contains(c)) {
        2
    } else {
        0
    }
}

/// A record while grouping duplicates; the derived order is the order within the result:
/// description, kind of key, key, then the rank in the group (not deleted, origin, time, ID).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct DupRow {
    d: u32,
    by_hash: bool,
    key: [u8; 16],
    del: bool,
    origin: u8,
    no_ts: bool,
    ts: i64,
    id: i64,
}

/// Computes the duplicate groups (ADR 0072) of the records in `<schema>.artifacts` (with `ids`
/// only this ID range) and writes them with the IDs shifted by `offset` to `main.dup_groups`.
/// `files`: descriptions whose record is the file itself (`source.kind: file`); their records
/// group by the SHA-256 of the medium (else of the field `sha256`), all others by identical
/// `data`. Groups never span descriptions. Deterministic: the rank in the group ends with the ID.
///
/// One pass over the records, the grouping itself in memory (40 bytes per record): as SQL with
/// window functions this was the most expensive step of finishing a case file (two sorts over
/// all records in SQLite, 20–40 s for 3.4 M records instead of about 3 s).
pub fn dup_groups(
    conn: &Connection,
    schema: &str,
    files: &[String],
    offset: i64,
    ids: Option<(i64, i64)>,
) -> Result<()> {
    use rusqlite::types::ValueRef;
    use sha2::{Digest, Sha256};
    let mut steps = Steps::new();
    let (lo, hi) = ids.unwrap_or((i64::MIN, i64::MAX));
    let list = files
        .iter()
        .map(|f| format!("'{}'", f.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let hash = if files.is_empty() {
        "NULL".to_string()
    } else {
        format!(
            "CASE WHEN a.description_id IN ({list}) THEN coalesce(\
               (SELECT dm.h FROM temp.dup_m dm WHERE dm.id = a.id), \
               CAST(json_extract(a.data, '$.sha256') AS TEXT)) END"
        )
    };
    // The first media hash per record in one pass: the index `artifact_media_artifact` is
    // dropped while a case file or case index is written, and a lookup per record would then
    // scan all links each time (hours for a few million records).
    conn.execute_batch(
        "DROP TABLE IF EXISTS temp.dup_m; CREATE TEMP TABLE dup_m (id INTEGER PRIMARY KEY, h TEXT);",
    )?;
    if !files.is_empty() {
        conn.execute(
            &format!(
                "INSERT INTO temp.dup_m(id, h) SELECT artifact_id, min(media_sha256) \
                 FROM {schema}.artifact_media WHERE artifact_id BETWEEN ?1 AND ?2 GROUP BY 1"
            ),
            params![lo, hi],
        )?;
    }
    steps.done("dup_groups: media hashes");
    // Content key: the first 128 bits of SHA-256 over `data` (or over the content hash of a
    // file); the kind of key is part of the group, so the two never meet.
    let key = |bytes: &[u8]| -> [u8; 16] {
        let mut k = [0u8; 16];
        k.copy_from_slice(&Sha256::digest(bytes)[..16]);
        k
    };
    let mut rows: Vec<DupRow> = vec![];
    {
        let mut descs: HashMap<String, u32> = HashMap::new();
        // Rank of the path per source file; records of a file follow one another.
        let mut ranks: HashMap<i64, u8> = HashMap::new();
        let mut path_of = conn.prepare(&format!(
            "SELECT path FROM {schema}.source_files WHERE id = ?1"
        ))?;
        let mut st = conn.prepare(&format!(
            "SELECT a.id, a.description_id, a.data, {hash}, a.source_ref, a.source_file_id, a.ts \
             FROM {schema}.artifacts a WHERE a.id BETWEEN ?1 AND ?2"
        ))?;
        let mut q = st.query(params![lo, hi])?;
        while let Some(r) = q.next()? {
            let id: i64 = r.get(0)?;
            let d = match r.get_ref(1)? {
                ValueRef::Text(t) => {
                    let t = String::from_utf8_lossy(t);
                    match descs.get(t.as_ref()) {
                        Some(&i) => i,
                        None => {
                            let i = u32::try_from(descs.len()).unwrap_or(u32::MAX);
                            descs.insert(t.into_owned(), i);
                            i
                        }
                    }
                }
                _ => u32::MAX,
            };
            let (by_hash, key) = match r.get_ref(3)? {
                ValueRef::Text(h) if !h.is_empty() => (true, key(h)),
                _ => match r.get_ref(2)? {
                    ValueRef::Text(t) | ValueRef::Blob(t) => (false, key(t)),
                    _ => (false, key(b"")),
                },
            };
            let source_ref = match r.get_ref(4)? {
                ValueRef::Text(t) => String::from_utf8_lossy(t),
                _ => "".into(),
            };
            let del = source_ref.starts_with("recovered:");
            let origin = if origin_rank(&source_ref, None) > 0 {
                4
            } else {
                match r.get::<_, Option<i64>>(5)? {
                    Some(f) => match ranks.get(&f) {
                        Some(&x) => x,
                        None => {
                            let path: Option<String> = path_of
                                .query_row([f], |p| p.get::<_, Option<String>>(0))
                                .optional()?
                                .flatten();
                            let x = origin_rank("", path.as_deref());
                            ranks.insert(f, x);
                            x
                        }
                    },
                    None => 0,
                }
            };
            let ts: Option<i64> = r.get(6)?;
            rows.push(DupRow {
                d,
                by_hash,
                key,
                del,
                origin,
                no_ts: ts.is_none(),
                ts: ts.unwrap_or(0),
                id,
            });
        }
    }
    steps.done("dup_groups: keys");
    rows.sort_unstable();
    // Groups with more than one record: (record, representative, rank, size, by content hash).
    let mut out: Vec<(i64, i64, i64, i64, bool)> = vec![];
    let mut start = 0;
    while start < rows.len() {
        let first = rows[start];
        let mut end = start + 1;
        while end < rows.len()
            && rows[end].d == first.d
            && rows[end].by_hash == first.by_hash
            && rows[end].key == first.key
        {
            end += 1;
        }
        if end - start > 1 {
            let n = i64::try_from(end - start).unwrap_or(i64::MAX);
            for (ord, row) in rows[start..end].iter().enumerate() {
                out.push((
                    row.id,
                    first.id,
                    i64::try_from(ord).unwrap_or(i64::MAX),
                    n,
                    first.by_hash,
                ));
            }
        }
        start = end;
    }
    drop(rows);
    out.sort_unstable_by_key(|x| x.0);
    {
        let mut add = conn.prepare(
            "INSERT INTO main.dup_groups(artifact_id, rep, ord, n, by_hash) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for (id, rep, ord, n, by_hash) in out {
            add.execute(params![id + offset, rep + offset, ord, n, by_hash])?;
        }
    }
    steps.done("dup_groups: groups");
    conn.execute_batch("DROP TABLE temp.dup_m;")?;
    Ok(())
}

fn events(conn: &Connection, descs: &[&Description]) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE derived_events (t INTEGER, artifact_id INTEGER, f INTEGER);",
    )?;
    let mut add_field = conn.prepare(
        "INSERT INTO event_fields(description_id, field, label, is_primary, n) VALUES (?1, ?2, ?3, ?4, 0)",
    )?;
    for d in descs {
        let primary = d.primary_time_field();
        let mut fields: Vec<&str> = d.timeline_fields();
        fields.sort_unstable();
        fields.dedup();
        for f in fields {
            let label = d
                .fields
                .get(f)
                .and_then(|x| x.label.clone())
                .unwrap_or_else(|| f.to_string());
            let is_primary = primary == Some(f);
            add_field.execute(params![d.id, f, label, is_primary])?;
            let fid = conn.last_insert_rowid();
            if is_primary {
                conn.execute(
                    "INSERT INTO temp.derived_events SELECT a.ts / 1000000, a.id, ?2 FROM artifacts a \
                     WHERE a.description_id = ?1 AND a.ts IS NOT NULL",
                    params![d.id, fid],
                )?;
            } else {
                conn.execute(
                    &format!(
                        "INSERT INTO temp.derived_events SELECT {JULIAN_MS}, a.id, ?3 FROM artifacts a \
                         WHERE a.description_id = ?2 AND julianday(json_extract(a.data, ?1)) IS NOT NULL"
                    ),
                    params![jpath(f), d.id, fid],
                )?;
            }
        }
    }
    drop(add_field);
    with_sort_runs(conn, || {
        conn.execute_batch(
            "INSERT INTO events(t, artifact_id, f) SELECT t, artifact_id, f FROM temp.derived_events ORDER BY t, artifact_id, f DESC; \
             DROP TABLE temp.derived_events;",
        )?;
        Ok(())
    })
}

/// Time series (hour, day) for `artifacts.ts` from the [`Tally`] and for events in one
/// pass over `events`; also count and ID span per time field.
fn time_counts(conn: &Connection, tally: &Tally) -> Result<()> {
    let mut rows: BTreeMap<(i64, i64, i64, i64), i64> = BTreeMap::new();
    let series: Vec<(i64, String)> = conn
        .prepare("SELECT id, description_id FROM description_stats ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    for (sid, d) in &series {
        if let Some(t) = tally.descs.get(d) {
            for (&hour, &n) in &t.hours {
                rows.insert((0, HOUR, hour, *sid), n);
                *rows.entry((0, DAY, hour.div_euclid(24), *sid)).or_default() += n;
            }
        }
    }
    let mut fields: BTreeMap<i64, (i64, i64, i64)> = BTreeMap::new();
    {
        let mut hours: HashMap<(i64, i64), i64> = HashMap::new();
        let mut st = conn.prepare("SELECT t, artifact_id, f FROM events")?;
        let mut q = st.query([])?;
        while let Some(r) = q.next()? {
            let (t, id, f): (i64, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
            *hours.entry((t.div_euclid(HOUR), f)).or_default() += 1;
            let e = fields.entry(f).or_insert((0, id, id));
            e.0 += 1;
            e.1 = e.1.min(id);
            e.2 = e.2.max(id);
        }
        for ((hour, f), n) in hours {
            rows.insert((1, HOUR, hour, f), n);
            *rows.entry((1, DAY, hour.div_euclid(24), f)).or_default() += n;
        }
    }
    let mut add = conn.prepare(
        "INSERT INTO time_counts(kind, level, slot, series, n) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for ((kind, level, slot, s), n) in rows {
        add.execute(params![kind, level, slot, s, n])?;
    }
    let mut up =
        conn.prepare("UPDATE event_fields SET n = ?2, min_id = ?3, max_id = ?4 WHERE id = ?1")?;
    for (f, (n, lo, hi)) in fields {
        up.execute(params![f, n, lo, hi])?;
    }
    Ok(())
}

/// A conversation during building; values like the aggregates of the live query
/// (`min`/`max` over text in byte order, NULL does not count).
#[derive(Default)]
struct ThreadAcc {
    last_ts: Option<i64>,
    n: i64,
    att: i64,
    first_id: i64,
    ps: Option<String>,
    ps2: Option<String>,
    pr: Option<String>,
    pr2: Option<String>,
    senders: BTreeSet<String>,
    recipients: BTreeSet<String>,
}

fn keep_min(slot: &mut Option<String>, v: &Option<String>) {
    if let Some(v) = v
        && slot.as_ref().is_none_or(|s| v < s)
    {
        *slot = Some(v.clone());
    }
}

fn keep_max(slot: &mut Option<String>, v: &Option<String>) {
    if let Some(v) = v
        && slot.as_ref().is_none_or(|s| v > s)
    {
        *slot = Some(v.clone());
    }
}

impl ThreadAcc {
    /// Participant line like the viewer's live query (`api::fill_participants`): per field the
    /// first 50 names (byte order like SQLite `ORDER BY`), merged, sorted, joined with ", ".
    fn summary(&self) -> String {
        let mut all: Vec<&str> = self.senders.iter().take(50).map(String::as_str).collect();
        for n in self.recipients.iter().take(50) {
            if !all.contains(&n.as_str()) {
                all.push(n);
            }
        }
        all.sort_unstable();
        all.join(", ")
    }
}

/// Sources of a merged case (`meta.sources`, ADR 0022): path prefixes; empty otherwise.
fn merged_prefixes(conn: &Connection) -> Vec<String> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = 'sources'", [], |r| {
            r.get(0)
        })
        .ok();
    raw.and_then(|r| serde_json::from_str::<Vec<serde_json::Value>>(&r).ok())
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s["prefix"].as_str().map(str::to_string))
        .collect()
}

/// Conversation key of a merged case: `<source> · <thread>`, so that conversations with the same name
/// from different devices stay separate. Without sources unchanged.
pub fn merged_thread(prefix: &str, thread: &str) -> String {
    format!("{prefix} · {thread}")
}

/// Conversations: per chat description one pass over its artifacts (thread, sender,
/// recipient, number of media), then `threads`, `thread_messages`, `thread_participants`.
/// In merged cases the source is part of the key ([`merged_thread`]).
fn threads(conn: &Connection, descs: &[&Description]) -> Result<()> {
    let prefixes = merged_prefixes(conn);
    let source_of = |path: &str| -> Option<&str> {
        prefixes
            .iter()
            .find(|p| {
                path.len() > p.len()
                    && path.starts_with(p.as_str())
                    && path.as_bytes()[p.len()] == b'/'
            })
            .map(String::as_str)
    };
    // Conversations in order of appearance, messages as (ID, index of the conversation).
    let mut accs: Vec<((String, String), ThreadAcc)> = vec![];
    let mut members: Vec<(i64, usize)> = vec![];
    for d in descs {
        let Some(chat) = d.views.as_ref().and_then(|v| v.chat.as_ref()) else {
            continue;
        };
        let recipient = match &chat.recipient {
            Some(_) => "CAST(json_extract(a.data, ?4) AS TEXT)",
            None => "NULL",
        };
        let mut st = conn.prepare(&format!(
            "SELECT a.id, a.ts, coalesce(CAST(json_extract(a.data, ?2) AS TEXT), ''), CAST(json_extract(a.data, ?3) AS TEXT), {recipient}, \
               (SELECT count(*) FROM artifact_media am WHERE am.artifact_id = a.id), \
               (SELECT s.path FROM source_files s WHERE s.id = a.source_file_id) \
             FROM artifacts a WHERE a.description_id = ?1 AND ?4 = ?4"
        ))?;
        let mut q = st.query(params![
            d.id,
            jpath(&chat.thread),
            jpath(&chat.sender),
            chat.recipient.as_deref().map(jpath).unwrap_or_default()
        ])?;
        let mut local: HashMap<String, usize> = HashMap::new();
        while let Some(r) = q.next()? {
            let id: i64 = r.get(0)?;
            let ts: Option<i64> = r.get(1)?;
            let mut thread: String = r.get(2)?;
            if let Some(p) = r
                .get::<_, Option<String>>(6)?
                .as_deref()
                .and_then(source_of)
            {
                thread = merged_thread(p, &thread);
            }
            let sender: Option<String> = r.get(3)?;
            let recipient: Option<String> = r.get(4)?;
            let media: i64 = r.get(5)?;
            let idx = match local.get(&thread) {
                Some(&i) => i,
                None => {
                    accs.push((
                        (d.id.clone(), thread.clone()),
                        ThreadAcc {
                            first_id: id,
                            ..Default::default()
                        },
                    ));
                    local.insert(thread, accs.len() - 1);
                    accs.len() - 1
                }
            };
            let t = &mut accs[idx].1;
            t.n += 1;
            t.att += media;
            t.first_id = t.first_id.min(id);
            if let Some(ts) = ts {
                t.last_ts = Some(t.last_ts.map_or(ts, |m| m.max(ts)));
            }
            keep_min(&mut t.ps, &sender);
            keep_max(&mut t.ps2, &sender);
            keep_min(&mut t.pr, &recipient);
            keep_max(&mut t.pr2, &recipient);
            if let Some(s) = sender {
                t.senders.insert(s);
            }
            if let Some(s) = recipient {
                t.recipients.insert(s);
            }
            members.push((id, idx));
        }
    }
    let mut order: Vec<usize> = (0..accs.len()).collect();
    order.sort_by(|a, b| accs[*a].0.cmp(&accs[*b].0));
    let mut add = conn.prepare(
        "INSERT INTO threads(description_id, thread, last_ts, n, att, first_id, path, sha256, ps, ps2, pr, pr2, participants) \
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, s.path, s.sha256, ?7, ?8, ?9, ?10, ?11 \
         FROM artifacts x JOIN source_files s ON s.id = x.source_file_id WHERE x.id = ?6",
    )?;
    let mut ids: Vec<i64> = vec![0; accs.len()];
    let mut names =
        conn.prepare("INSERT INTO thread_participants(thread_id, name) VALUES (?1, ?2)")?;
    for &i in &order {
        let (key, t) = &accs[i];
        add.execute(params![
            key.0,
            key.1,
            t.last_ts,
            t.n,
            t.att,
            t.first_id,
            t.ps,
            t.ps2,
            t.pr,
            t.pr2,
            t.summary()
        ])?;
        let id = conn.last_insert_rowid();
        ids[i] = id;
        let union: BTreeSet<&String> = t.senders.iter().chain(t.recipients.iter()).collect();
        for n in union {
            names.execute(params![id, n])?;
        }
    }
    members.sort_unstable_by_key(|m| m.0);
    let mut link =
        conn.prepare("INSERT INTO thread_messages(artifact_id, thread_id) VALUES (?1, ?2)")?;
    for (id, i) in members {
        link.execute(params![id, ids[i]])?;
    }
    Ok(())
}

fn locations(conn: &Connection, descs: &[&Description]) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE derived_locations (artifact_id INTEGER, description_id TEXT, lat REAL, lon REAL, t INTEGER, label TEXT);",
    )?;
    for d in descs {
        let Some(m) = d.views.as_ref().and_then(|v| v.map.as_ref()) else {
            continue;
        };
        let label = if m.label.is_some() {
            "CAST(json_extract(a.data, ?4) AS TEXT)"
        } else {
            "NULL"
        };
        // `views.map.time` names the time of the position (e.g. when a photo was taken, not when
        // it was added); `data` holds it as UTC ISO text. Without it, or where it is empty, the
        // record's primary time.
        let time = if m.time.is_some() {
            "coalesce(CAST(round(unixepoch(json_extract(a.data, ?5), 'subsec') * 1000) AS INTEGER), a.ts / 1000000)"
        } else {
            "a.ts / 1000000"
        };
        conn.execute(
            &format!(
                "INSERT INTO temp.derived_locations \
                 SELECT a.id, a.description_id, CAST(json_extract(a.data, ?2) AS REAL), CAST(json_extract(a.data, ?3) AS REAL), \
                   {time}, {label} \
                 FROM artifacts a WHERE a.description_id = ?1 AND ?4 = ?4 AND ?5 = ?5 \
                   AND json_type(a.data, ?2) IN ('integer', 'real') AND json_type(a.data, ?3) IN ('integer', 'real')"
            ),
            params![
                d.id,
                jpath(&m.lat),
                jpath(&m.lon),
                m.label.as_deref().map(jpath).unwrap_or_default(),
                m.time.as_deref().map(jpath).unwrap_or_default()
            ],
        )?;
    }
    conn.execute_batch(
        "INSERT INTO locations(artifact_id, description_id, lat, lon, t, label) \
           SELECT artifact_id, description_id, lat, lon, t, label FROM temp.derived_locations \
           WHERE lat BETWEEN -90 AND 90 AND lon BETWEEN -180 AND 180 ORDER BY artifact_id; \
         DROP TABLE temp.derived_locations;",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::path_origin_rank;

    /// Only FLOW's own tree of deleted files counts as deleted, not a real folder of that name
    /// (`[[deleted]]`) or one that merely ends like it.
    #[test]
    fn only_the_deleted_tree_ranks_as_deleted() {
        assert_eq!(path_origin_rank("[deleted]/mft/a.db"), 3);
        assert_eq!(path_origin_rank("p2/[deleted]/mft/a.db"), 3);
        assert_eq!(path_origin_rank("[deleted]/carved/db/f0-1.db"), 4);
        for p in [
            "[[deleted]]/mft/a.db",
            "x[deleted]/mft/a.db",
            "x[carved]/a.db",
            "a.db",
        ] {
            assert_eq!(path_origin_rank(p), 0, "{p}");
        }
    }
}
