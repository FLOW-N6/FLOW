//! Writer for the case file. The order of the calls determines the row IDs; the caller
//! (engine) ensures a deterministic order.

use crate::{CaseError, MIGRATIONS, Result, SCHEMA_VERSION, record_key, record_key_nth};
use flown6_catalog::Description;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct SourceFileRow {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    /// Empty if MD5 is not selected.
    pub md5: String,
    pub sha1: Option<String>,
    pub mtime: Option<i64>,
    pub ctime: Option<i64>,
    pub atime: Option<i64>,
    pub btime: Option<i64>,
    pub inode: Option<String>,
    /// Times that are local wall-clock time with an unknown zone (`mtime,atime,…`, schema 11);
    /// `None` if all are UTC.
    pub local_times: Option<String>,
    /// `mtime`, `ctime`, `atime`, `btime` in Unix milliseconds where the file system keeps
    /// sub-second precision (schema 12, `source_files.<time>_ms`); `None` otherwise.
    pub times_ms: [Option<i64>; 4],
    /// NTFS `$FILE_NAME` times (mtime, ctime, atime, btime) in Unix milliseconds (schema 12).
    pub fn_times: [Option<i64>; 4],
    /// Why the hashes do not cover the whole recorded size (`not hashed: …`, `partial: …`;
    /// schema 12); `None` when the whole file was hashed.
    pub hash_note: Option<String>,
    /// Bytes the hashes cover when that is not `size` (0 = not hashed; schema 12).
    pub hashed_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct ArtifactRow {
    pub description_id: String,
    pub source_file_id: i64,
    pub source_ref: String,
    pub ts: Option<i64>,
    pub data: String,
    pub error: Option<String>,
    /// JSON object {field: raw value} of the datetime fields before conversion; `None` without a value.
    pub time_raw: Option<String>,
    /// JSON object {field: raw value} of the non-datetime fields whose stored value differs from
    /// the source (failed conversion, `values:` mapping, `zero_null`); `None` without such a field.
    pub raw_values: Option<String>,
    /// `wal`: the content exists only in the SQLite WAL (schema 11); `None` otherwise.
    pub origin: Option<String>,
    /// Datetime fields in local time with an unknown zone, stored as if UTC (`tz: local`,
    /// comma-separated, schema 12); `None` if there is none.
    pub local_times: Option<String>,
    /// The field `ts` came from when it is not the primary time field (fallback, schema 12).
    pub ts_field: Option<String>,
}

/// How a `media_ref` path got to its file (`artifact_media.match_method`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaMatch {
    /// The path appears as is in the image.
    Exact,
    /// Relative to an ancestor of the source file.
    Ancestor,
    /// Only via the file name (suffix); with several candidates the longest common
    /// prefix with the source file wins, then path order.
    Name,
}

impl MediaMatch {
    pub fn as_str(self) -> &'static str {
        match self {
            MediaMatch::Exact => "exact",
            MediaMatch::Ancestor => "ancestor",
            MediaMatch::Name => "name",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MediaRow {
    pub sha256: String,
    pub md5: String,
    pub sha1: Option<String>,
    pub mime: Option<String>,
    pub size: u64,
    pub source_file_id: Option<i64>,
    pub offset: Option<i64>,
    pub length: Option<i64>,
    pub thumb: Option<Vec<u8>>,
    /// Perceptual hash of an image (similarity index, ADR 0019).
    pub perceptual: Option<crate::pdq::Perceptual>,
}

pub struct CaseWriter {
    conn: Connection,
    path: PathBuf,
    /// `CREATE INDEX` of the deferred indexes, in order.
    deferred: Vec<String>,
    /// Likewise for the derived tables (schema 5), created after they are filled.
    deferred_derived: Vec<String>,
    /// Last looked-up source file (ID, path) for `record_key`; artifacts come file by file.
    last_path: std::cell::RefCell<Option<(i64, String)>>,
    /// Counters for the derived structures, kept up to date while inserting.
    tally: std::cell::RefCell<crate::derived::Tally>,
    /// [`WriterOptions::content_index`].
    content_index: Option<bool>,
}

/// Error text of [`CaseWriter::finish_cancellable`] after a cancellation between its steps.
pub const CANCELLED: &str = "Cancelled";

/// Indexes that are created only after loading: building them once sorted is much faster
/// than updating them on every insert. The definitions are in the migrations.
pub(crate) const DEFERRED_INDEXES: [&str; 5] = [
    "artifacts_ts",
    "artifacts_desc_ts",
    "artifacts_record_key",
    "artifact_media_artifact",
    "artifact_media_sha",
];

/// Settings for writing a case file.
#[derive(Debug, Clone, Copy)]
pub struct WriterOptions {
    /// SQLite page cache in KiB.
    pub cache_kib: u64,
    /// Content index for the content filter (ADR 0067): explicitly on or off; `None` = on from
    /// [`crate::derived::CONTENT_INDEX_AUTO_MIN`] records.
    pub content_index: Option<bool>,
    /// Full-text index with folding of German spellings (ß/ss, ä/ae …; tokenizer
    /// [`crate::fold::TOKENIZER`]). Default off: the index as before.
    pub fts_fold: bool,
}

impl Default for WriterOptions {
    fn default() -> Self {
        WriterOptions {
            cache_kib: 262_144,
            content_index: None,
            fts_fold: false,
        }
    }
}

/// Physical memory (total, available) in bytes; set by the engine
/// ([`set_memory_probe`]). Without it the writer keeps all temporary data in memory, as it did
/// before it could ask.
static MEMORY_PROBE: std::sync::RwLock<Option<MemoryProbe>> = std::sync::RwLock::new(None);

/// Reads (total, available) physical memory in bytes.
pub type MemoryProbe = fn() -> Option<(u64, u64)>;

/// Tells the writer how to read the machine's memory (`flown6_engine::resources::memory`); the
/// finishing step then keeps its temporary data in memory only when it fits
/// ([`temp_in_memory`]).
pub fn set_memory_probe(probe: MemoryProbe) {
    *MEMORY_PROBE.write().unwrap_or_else(|e| e.into_inner()) = Some(probe);
}

/// May the finishing step of a case file of `db_bytes` keep its temporary data (the event table,
/// the sorts of the index builds) in memory? Yes while the memory available above a reserve of a
/// tenth of the machine holds the whole file once: then nothing spills to disk (fast). Otherwise
/// the temporary data goes to files, and SQLite keeps only its page cache of it in memory.
/// Unknown memory: in memory.
pub fn temp_in_memory(db_bytes: u64, memory: Option<(u64, u64)>) -> bool {
    match memory {
        Some((total, avail)) => avail.saturating_sub(total / 10) >= db_bytes,
        None => true,
    }
}

/// Replaces the (empty) full-text table of a new case file with one that folds German spellings.
fn fts_fold_ddl() -> String {
    format!(
        "DROP TABLE artifacts_fts; CREATE VIRTUAL TABLE artifacts_fts USING fts5(data, \
         content='artifacts', content_rowid='id', {});",
        crate::fold::FTS_TOKENIZE
    )
}

impl CaseWriter {
    /// Creates a new case file. An existing file at the destination path is replaced
    /// (including `-wal`/`-shm`); the sidecar `case.notes.db` stays untouched.
    pub fn create(path: &Path) -> Result<CaseWriter> {
        CaseWriter::create_with(path, WriterOptions::default())
    }

    /// Like [`CaseWriter::create`], with its own cache size.
    pub fn create_with(path: &Path, opts: WriterOptions) -> Result<CaseWriter> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        for suffix in ["", "-wal", "-shm", "-journal", ".vacuum"] {
            let p = crate::with_suffix(path, suffix);
            if p.exists() {
                std::fs::remove_file(&p)?;
            }
        }
        let conn = Connection::open(path)?;
        crate::untrusted_schema(&conn)?;
        // Large page cache: FTS build and VACUUM at the end would otherwise run over many small
        // disk accesses. Foreign keys are not checked per row while loading, but once in
        // `finish` (`foreign_key_check`).
        // `threads` with temporary files: helper threads for large sorts (indexes, sorted
        // inserts, [`crate::derived::with_sort_runs`]); SQLite sorts in memory on one thread
        // only. The result does not depend on it, all sort keys are unique.
        // `FLOWN6_SORT_IN_MEMORY`: no temporary files (no room in the temporary folder).
        let temp_store = if std::env::var_os("FLOWN6_SORT_IN_MEMORY").is_some() {
            "MEMORY"
        } else {
            "FILE"
        };
        let sort_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        // Journal in memory instead of WAL: the whole run is one transaction on a new file.
        // In WAL every page would first be written there and copied into the file at the end (double
        // write work, double space on the disk). The rollback journal holds only the
        // pages that already existed before `BEGIN` (the empty schema); savepoints remain possible.
        // Nobody reads the file during the run (the engine writes to `<out>.partial`).
        conn.execute_batch(&format!(
            "PRAGMA journal_mode = MEMORY; PRAGMA synchronous = OFF; PRAGMA foreign_keys = OFF; PRAGMA page_size = 4096; PRAGMA cache_size = -{}; PRAGMA temp_store = {temp_store}; PRAGMA threads = {sort_threads};",
            opts.cache_kib.max(2048)
        ))?;
        for m in MIGRATIONS {
            conn.execute_batch(m)?;
        }
        if opts.fts_fold {
            // Same table as migration 001, with the folding tokenizer; filled by `rebuild` in
            // `finish` like the plain one.
            conn.execute_batch(&fts_fold_ddl())?;
        }
        let take = |names: &[&str]| -> Result<Vec<String>> {
            let mut out = Vec::new();
            for name in names {
                let sql: String = conn.query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    [name],
                    |r| r.get(0),
                )?;
                conn.execute_batch(&format!("DROP INDEX {name};"))?;
                out.push(sql);
            }
            Ok(out)
        };
        let deferred = take(&DEFERRED_INDEXES)?;
        let deferred_derived = take(&crate::derived::INDEXES)?;
        conn.execute(
            "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)",
            [SCHEMA_VERSION.to_string()],
        )?;
        conn.execute_batch("BEGIN")?;
        Ok(CaseWriter {
            conn,
            path: path.to_path_buf(),
            deferred,
            deferred_derived,
            last_path: std::cell::RefCell::new(None),
            tally: Default::default(),
            content_index: opts.content_index,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    /// Changes an existing meta value in place (the row keeps its position,
    /// so the case file stays independent of when the value is settled).
    pub fn update_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE meta SET value = ?2 WHERE key = ?1",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn add_description(&self, id: &str, version: u32, sha256: &str, yaml: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO descriptions(id, version, sha256, yaml) VALUES (?1, ?2, ?3, ?4)",
            params![id, version, sha256, yaml],
        )?;
        Ok(())
    }

    /// Inserts a source file or returns the ID of the existing one (path is unique).
    pub fn add_source_file(&self, f: &SourceFileRow) -> Result<i64> {
        if let Some(id) = self.source_file_id(&f.path)? {
            return Ok(id);
        }
        let mut st = self.conn.prepare_cached(
            "INSERT INTO source_files(path, size, sha256, md5, sha1, mtime, ctime, atime, btime, inode, local_times, \
             mtime_ms, ctime_ms, atime_ms, btime_ms, fn_mtime, fn_ctime, fn_atime, fn_btime, hash_note, hashed_bytes) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
        )?;
        let [mm, cm, am, bm] = f.times_ms;
        let [fm, fc, fa, fb] = f.fn_times;
        st.execute(params![
            f.path,
            f.size as i64,
            f.sha256,
            f.md5,
            f.sha1,
            f.mtime,
            f.ctime,
            f.atime,
            f.btime,
            f.inode,
            f.local_times,
            mm,
            cm,
            am,
            bm,
            fm,
            fc,
            fa,
            fb,
            f.hash_note,
            f.hashed_bytes.map(|b| i64::try_from(b).unwrap_or(i64::MAX))
        ])?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn source_file_id(&self, path: &str) -> Result<Option<i64>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT id FROM source_files WHERE path = ?1")?;
        Ok(st.query_row([path], |r| r.get(0)).optional()?)
    }

    /// Inserts an artifact. `record_key` is created here from description, path of the source file
    /// and `source_ref`; equal keys are numbered by [`CaseWriter::finish`].
    pub fn add_artifact(&self, a: &ArtifactRow) -> Result<i64> {
        let key = {
            let mut last = self.last_path.borrow_mut();
            if last.as_ref().is_none_or(|(id, _)| *id != a.source_file_id) {
                let path: String = self
                    .conn
                    .prepare_cached("SELECT path FROM source_files WHERE id = ?1")?
                    .query_row([a.source_file_id], |r| r.get(0))
                    .optional()?
                    .unwrap_or_default();
                *last = Some((a.source_file_id, path));
            }
            let path = last.as_ref().map_or("", |(_, p)| p.as_str());
            record_key(&a.description_id, path, &a.source_ref)
        };
        let mut st = self
            .conn
            .prepare_cached("INSERT INTO artifacts(description_id, source_file_id, source_ref, ts, data, error, record_key, time_raw, raw_values, origin, local_times, ts_field) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)")?;
        st.execute(params![
            a.description_id,
            a.source_file_id,
            a.source_ref,
            a.ts,
            a.data,
            a.error,
            key,
            a.time_raw,
            a.raw_values,
            a.origin,
            a.local_times,
            a.ts_field
        ])?;
        let id = self.conn.last_insert_rowid();
        self.tally.borrow_mut().add(
            &a.description_id,
            a.source_file_id,
            id,
            a.ts,
            a.error.is_some(),
            crate::is_deleted(&a.source_ref),
        );
        Ok(id)
    }

    /// Records which variant applied or that no structure matched.
    pub fn add_description_file(
        &self,
        description_id: &str,
        source_file_id: i64,
        variant: Option<&str>,
        uncovered: bool,
        detail: Option<&str>,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT OR REPLACE INTO description_files(description_id, source_file_id, variant, uncovered, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                description_id,
                source_file_id,
                variant,
                uncovered,
                detail
            ])?;
        Ok(())
    }

    /// Filmstrip of a video (schema 9); existing stills stay.
    pub fn add_video_frames(
        &self,
        sha256: &str,
        frames: &[crate::thumb::VideoFrame],
    ) -> Result<()> {
        let mut st = self.conn.prepare_cached(
            "INSERT OR IGNORE INTO video_frames(sha256, idx, t_ms, jpeg) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (i, f) in frames.iter().enumerate() {
            st.execute(params![sha256, i as i64, f.t_ms, f.jpeg])?;
        }
        Ok(())
    }

    /// Inserts a medium; an already existing hash is not overwritten.
    pub fn add_media(&self, m: &MediaRow) -> Result<()> {
        let mut st = self.conn.prepare_cached(
            "INSERT OR IGNORE INTO media(sha256, md5, sha1, mime, size, source_file_id, offset, length, thumb) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?;
        st.execute(params![
            m.sha256,
            m.md5,
            m.sha1,
            m.mime,
            m.size as i64,
            m.source_file_id,
            m.offset,
            m.length,
            m.thumb
        ])?;
        self.add_perceptual(m)
    }

    /// Perceptual hash of a medium; an existing one stays.
    fn add_perceptual(&self, m: &MediaRow) -> Result<()> {
        if let Some(p) = &m.perceptual {
            let mut st = self.conn.prepare_cached(
                "INSERT OR IGNORE INTO perceptual(sha256, pdq, dihedral, quality, color) VALUES (?1,?2,?3,?4,?5)",
            )?;
            st.execute(params![
                m.sha256,
                p.pdq,
                p.dihedral.join(","),
                i64::from(p.quality),
                p.color
            ])?;
        }
        Ok(())
    }

    /// Completes a medium another source already gave: only columns that are empty there are
    /// filled (a source run without MD5/SHA-1 or thumbnails must not hide what a later source
    /// knows). Source file, offset and length stay those of the first source.
    pub fn fill_media(&self, m: &MediaRow) -> Result<()> {
        let mut st = self.conn.prepare_cached(
            "UPDATE media SET md5 = CASE WHEN md5 = '' THEN ?2 ELSE md5 END, sha1 = coalesce(sha1, ?3), \
               mime = coalesce(mime, ?4), thumb = coalesce(thumb, ?5) \
             WHERE sha256 = ?1 AND ((md5 = '' AND ?2 != '') OR (sha1 IS NULL AND ?3 IS NOT NULL) \
               OR (mime IS NULL AND ?4 IS NOT NULL) OR (thumb IS NULL AND ?5 IS NOT NULL))",
        )?;
        st.execute(params![m.sha256, m.md5, m.sha1, m.mime, m.thumb])?;
        self.add_perceptual(m)
    }

    pub fn has_video_frames(&self, sha256: &str) -> Result<bool> {
        let mut st = self
            .conn
            .prepare_cached("SELECT 1 FROM video_frames WHERE sha256 = ?1")?;
        Ok(st.exists([sha256])?)
    }

    pub fn has_media(&self, sha256: &str) -> Result<bool> {
        let mut st = self
            .conn
            .prepare_cached("SELECT 1 FROM media WHERE sha256 = ?1")?;
        Ok(st.exists([sha256])?)
    }

    pub fn link_media(&self, artifact_id: i64, sha256: &str, field: &str) -> Result<()> {
        self.link_media_via(artifact_id, sha256, field, None)
    }

    /// Links a medium and records how a path was matched: kind and number of
    /// candidates (`None` for embedded blobs).
    pub fn link_media_via(
        &self,
        artifact_id: i64,
        sha256: &str,
        field: &str,
        matched: Option<(MediaMatch, u32)>,
    ) -> Result<()> {
        let mut st = self.conn.prepare_cached(
            "INSERT INTO artifact_media(artifact_id, media_sha256, field, match_method, match_candidates) VALUES (?1,?2,?3,?4,?5)",
        )?;
        st.execute(params![
            artifact_id,
            sha256,
            field,
            matched.map(|(m, _)| m.as_str()),
            matched.map(|(_, n)| i64::from(n))
        ])?;
        Ok(())
    }

    /// Numbers equal `record_key`s in ID order (`.2`, `.3`, …). They are only equal with
    /// the same description, source file and `source_ref`, i.e. almost never; so the unique
    /// index is tried first and numbering happens only on a conflict.
    fn unique_record_keys(&self, index_sql: &str) -> Result<()> {
        self.conn.execute_batch("SAVEPOINT record_keys")?;
        match self.conn.execute_batch(index_sql) {
            Ok(()) => {
                self.conn.execute_batch("RELEASE record_keys")?;
                return Ok(());
            }
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                self.conn
                    .execute_batch("ROLLBACK TO record_keys; RELEASE record_keys")?;
            }
            Err(e) => return Err(e.into()),
        }
        let dups: Vec<(i64, String)> = {
            let mut st = self.conn.prepare(
                "SELECT id, record_key FROM artifacts WHERE record_key IN \
                 (SELECT record_key FROM artifacts GROUP BY record_key HAVING count(*) > 1) ORDER BY record_key, id",
            )?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let mut up = self
            .conn
            .prepare("UPDATE artifacts SET record_key = ?2 WHERE id = ?1")?;
        let mut prev: Option<&str> = None;
        let mut n = 0u32;
        for (id, key) in &dups {
            n = if prev == Some(key.as_str()) { n + 1 } else { 1 };
            prev = Some(key.as_str());
            if n > 1 {
                up.execute(params![id, record_key_nth(key, n)])?;
            }
        }
        drop(up);
        self.conn.execute_batch(index_sql)?;
        Ok(())
    }

    /// Finishes the case file: check foreign keys, indexes, derived structures
    /// (schema 5, [`crate::derived`]), typed views, FTS index, checkpoint, VACUUM, journal
    /// back to DELETE, so the file stands alone.
    pub fn finish(self, descriptions: &[&Description]) -> Result<()> {
        self.finish_with(descriptions, &mut |_| {})
    }

    /// Like [`CaseWriter::finish`], reports the steps to `progress` (they take seconds to minutes
    /// for large cases).
    pub fn finish_with(
        self,
        descriptions: &[&Description],
        progress: &mut dyn FnMut(&str),
    ) -> Result<()> {
        self.finish_cancellable(descriptions, progress, None)
    }

    /// Like [`CaseWriter::finish_with`]; once `cancel` is set the finishing step stops: the
    /// running SQLite statement is interrupted (index builds, full-text and content index take
    /// minutes on large cases) and the result is an error. The file is then incomplete and must
    /// be discarded – the engine writes to `<out>.partial` and removes it. Interrupting does not
    /// change what a finished file contains.
    pub fn finish_cancellable(
        self,
        descriptions: &[&Description],
        progress: &mut dyn FnMut(&str),
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<()> {
        use std::sync::atomic::Ordering;
        let stop = cancel.clone();
        let stopped = move || stop.as_ref().is_some_and(|c| c.load(Ordering::Relaxed));
        // A watcher interrupts the running statement once the flag is set; it ends with the
        // finishing step (the guard sets `done` on every return path).
        struct Done(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Done {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _done = Done(done.clone());
        if let Some(c) = cancel {
            let handle = self.conn.get_interrupt_handle();
            let done = done.clone();
            std::thread::Builder::new()
                .name("flown6-finish-cancel".into())
                .spawn(move || {
                    while !done.load(Ordering::Relaxed) {
                        if c.load(Ordering::Relaxed) {
                            handle.interrupt();
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                })
                .map_err(CaseError::Io)?;
        }
        let check = || {
            if stopped() {
                Err(CaseError::Other(CANCELLED.into()))
            } else {
                Ok(())
            }
        };
        self.choose_temp_store();
        let broken: i64 =
            self.conn
                .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                    r.get(0)
                })?;
        if broken > 0 {
            return Err(CaseError::Other(format!(
                "{broken} row(s) violate foreign keys"
            )));
        }
        check()?;
        progress("Indexes …");
        crate::derived::with_sort_runs(&self.conn, || {
            for sql in &self.deferred {
                if sql.contains("artifacts_record_key") {
                    self.unique_record_keys(sql)?;
                } else {
                    self.conn.execute_batch(sql)?;
                }
            }
            Ok(())
        })?;
        check()?;
        progress("Conversations, timeline, map and counters …");
        crate::derived::build(&self.conn, descriptions, &self.tally.borrow())?;
        crate::store_table_counts(&self.conn)?;
        crate::derived::with_sort_runs(&self.conn, || {
            for sql in &self.deferred_derived {
                self.conn.execute_batch(sql)?;
            }
            Ok(())
        })?;
        for (d, name) in view_names(descriptions) {
            self.conn.execute_batch(&view_sql_named(d, &name))?;
        }
        check()?;
        progress("Full-text index …");
        // Large buffer and no intermediate merges: fewer, larger segments, faster and
        // without free pages afterwards. The values are in `artifacts_fts_config`.
        self.conn.execute_batch(
            "INSERT INTO artifacts_fts(artifacts_fts, rank) VALUES ('hashsize', 67108864); \
             INSERT INTO artifacts_fts(artifacts_fts, rank) VALUES ('automerge', 0); \
             INSERT INTO artifacts_fts(artifacts_fts) VALUES ('rebuild');",
        )?;
        // Content index (ADR 0067): by default only for large cases, where the content filter
        // would otherwise read all record data.
        let records = crate::derived::record_count(&self.conn)?;
        if crate::derived::content_index_wanted(self.content_index, records) {
            check()?;
            progress("Content index …");
            crate::derived::content_index(&self.conn, 0, &mut |_, _| {}, &stopped)?;
        }
        check()?;
        self.conn.execute_batch("COMMIT")?;
        progress("Finishing the file …");
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")?;
        // VACUUM rewrites the whole file; only needed if a notable number of pages are free (the
        // decision depends only on the content, the case file stays deterministic).
        let (free, pages): (i64, i64) = self.conn.query_row(
            "SELECT (SELECT freelist_count FROM pragma_freelist_count), (SELECT page_count FROM pragma_page_count)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if free * 50 > pages {
            return self.vacuum_into_place();
        }
        self.conn.close().map_err(|(_, e)| CaseError::Sql(e))?;
        sync_file(&self.path)
    }

    /// Temporary data of the finishing step: files by default ([`CaseWriter::create_with`],
    /// helper threads for the sorts, memory stays bounded); in memory only with
    /// `FLOWN6_SORT_IN_MEMORY` (no room in the temporary folder) or when SQLite refuses the
    /// switch. Without the default, a machine whose memory holds the whole file
    /// ([`temp_in_memory`]) keeps it in memory. With files the temporary database gets the page
    /// cache of the main one (its default is 2 MiB): the event table would otherwise go to disk
    /// page by page. Possible only while no temporary table exists (they are created later, by
    /// the derived structures). The content of the case file does not depend on it.
    fn choose_temp_store(&self) {
        if std::env::var_os("FLOWN6_SORT_IN_MEMORY").is_some() {
            return;
        }
        let mode: i64 = self
            .conn
            .query_row("PRAGMA temp_store", [], |r| r.get(0))
            .unwrap_or(0);
        if mode != 1 {
            // Not the default of `create_with` (files): decide by the memory, if known.
            let Some(probe) = *MEMORY_PROBE.read().unwrap_or_else(|e| e.into_inner()) else {
                return;
            };
            let size: rusqlite::Result<i64> = self.conn.query_row(
                "SELECT (SELECT page_count FROM pragma_page_count) * (SELECT page_size FROM pragma_page_size)",
                [],
                |r| r.get(0),
            );
            let Ok(size) = size else { return };
            if temp_in_memory(size.max(0) as u64, probe()) {
                return;
            }
        }
        let cache: i64 = self
            .conn
            .query_row("PRAGMA cache_size", [], |r| r.get(0))
            .unwrap_or(-2000);
        let _ = self.conn.execute_batch(&format!(
            "PRAGMA temp_store = FILE; PRAGMA temp.cache_size = {cache};"
        ));
    }

    /// Compacts the file: `VACUUM INTO` a copy next to it, then the copy replaces the file.
    /// A plain `VACUUM` builds the compacted copy in temporary storage first (with
    /// `temp_store = MEMORY` the whole case file in memory: gigabytes for a large case) and
    /// then writes it back; this way the copy goes straight to the disk, with memory for the
    /// page cache only. Same content and page layout; the copy is a fresh file, so its header
    /// does not carry the change counter of the original (deterministic either way).
    fn vacuum_into_place(self) -> Result<()> {
        let mut copy = self.path.as_os_str().to_owned();
        copy.push(".vacuum");
        let copy = PathBuf::from(copy);
        let Some(target) = copy.to_str().map(str::to_string) else {
            // Not expressible as SQL text: compact in place as before.
            self.conn.execute_batch("VACUUM;")?;
            self.conn.close().map_err(|(_, e)| CaseError::Sql(e))?;
            return sync_file(&self.path);
        };
        if copy.exists() {
            std::fs::remove_file(&copy)?;
        }
        let done = self.conn.execute("VACUUM INTO ?1", [&target]);
        self.conn.close().map_err(|(_, e)| CaseError::Sql(e))?;
        if let Err(e) = done {
            let _ = std::fs::remove_file(&copy);
            return Err(e.into());
        }
        // On the disk before it replaces the original: a crash leaves either file whole.
        sync_file(&copy)?;
        std::fs::rename(&copy, &self.path)?;
        #[cfg(unix)]
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty())
            && let Ok(d) = std::fs::File::open(dir)
        {
            let _ = d.sync_all();
        }
        Ok(())
    }
}

/// Writes a finished file through to the disk. Case files are written without journal and sync;
/// the caller renames them over the previous one, and a power failure after that rename could
/// otherwise leave a case file that lacks pages.
pub(crate) fn sync_file(path: &Path) -> Result<()> {
    #[cfg(test)]
    SYNCED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(path.to_path_buf());
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .sync_all()?;
    Ok(())
}

/// Files synced so far, for the tests (a missing sync shows only after a power failure).
#[cfg(test)]
pub(crate) static SYNCED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Unique view names for a set of description files. `view_name()` maps both `.` and
/// `-` in the package name to `_`, so different IDs can collide. Deterministic:
/// sorted by ID (duplicate IDs once), the first keeps the name, further ones get `_2`,
/// `_3`, … (without hitting another base name).
pub fn view_names<'a>(descriptions: &[&'a Description]) -> Vec<(&'a Description, String)> {
    let mut ds: Vec<&'a Description> = descriptions.to_vec();
    ds.sort_by(|a, b| a.id.cmp(&b.id));
    ds.dedup_by(|a, b| a.id == b.id);
    let bases: std::collections::BTreeSet<String> = ds.iter().map(|d| d.view_name()).collect();
    let mut used = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(ds.len());
    for d in ds {
        let base = d.view_name();
        let mut name = base.clone();
        let mut n = 2;
        while used.contains(&name) || (name != base && bases.contains(&name)) {
            name = format!("{base}_{n}");
            n += 1;
        }
        used.insert(name.clone());
        out.push((d, name));
    }
    out
}

/// Typed view per description file, generated from `fields`.
pub fn view_sql(d: &Description) -> String {
    view_sql_named(d, &d.view_name())
}

/// Like [`view_sql`], with a given view name (see [`view_names`]).
pub fn view_sql_named(d: &Description, view_name: &str) -> String {
    let name = view_name.replace('"', "\"\"");
    let id = d.id.replace('\'', "''");
    let mut cols = vec![
        "id".to_string(),
        "ts".to_string(),
        "source_file_id".to_string(),
        "source_ref".to_string(),
        "error".to_string(),
    ];
    for field in d.fields.keys() {
        let alias =
            if ["id", "ts", "source_file_id", "source_ref", "error"].contains(&field.as_str()) {
                format!("f_{field}")
            } else {
                field.clone()
            };
        // Double quotes for the JSON path, single ones for the SQL literal.
        let json_key = field.replace('"', "\\\"").replace('\'', "''");
        // json_extract returns objects/lists (json, blob) as JSON text, scalars typed.
        let expr = format!("json_extract(data, '$.\"{json_key}\"')");
        cols.push(format!("{expr} AS \"{}\"", alias.replace('"', "\"\"")));
    }
    format!(
        "DROP VIEW IF EXISTS \"{name}\";\nCREATE VIEW \"{name}\" AS SELECT {} FROM artifacts WHERE description_id = '{id}';\n",
        cols.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = r#"
schema: 1
id: android/com.example.chat/messages
version: 1
app: { package: com.example.chat, versions: [] }
platform: android
category: messaging
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id, 2 AS ts" }
fields:
  id: { from: id, type: string, key: true }
  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;

    fn write(path: &Path, created_at: &str) {
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let w = CaseWriter::create(path).expect("create");
        w.set_meta("created_at", created_at).expect("meta");
        w.add_description(&d.id, 1, "abc", YAML).expect("desc");
        let sf = w
            .add_source_file(&SourceFileRow {
                path: "a.db".into(),
                size: 1,
                sha256: "s".into(),
                md5: "m".into(),
                sha1: None,
                mtime: Some(1),
                ctime: None,
                atime: None,
                btime: None,
                inode: None,
                local_times: None,
                ..Default::default()
            })
            .expect("sf");
        w.add_artifact(&ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: "rowid:1".into(),
            ts: Some(2_000_000),
            data: r#"{"id":"1","timestamp":"1970-01-01T00:00:00.002Z"}"#.into(),
            error: None,
            time_raw: Some(r#"{"timestamp":2}"#.into()),
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .expect("artifact");
        w.finish(&[&d]).expect("finish");
    }

    /// With `fts_fold` the full-text index folds German spellings (ß/ss, ü/ue); without it the
    /// index stays as before (plain `unicode61`, no folding).
    #[test]
    fn fts_fold_is_opt_in() {
        let dir = tempfile::tempdir().expect("tmp");
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let make = |name: &str, fold: bool| {
            let path = dir.path().join(name);
            let w = CaseWriter::create_with(
                &path,
                WriterOptions {
                    fts_fold: fold,
                    ..Default::default()
                },
            )
            .expect("create");
            w.add_description(&d.id, 1, "abc", YAML).expect("desc");
            let sf = w
                .add_source_file(&SourceFileRow {
                    path: "a.db".into(),
                    size: 1,
                    sha256: "s".into(),
                    md5: "m".into(),
                    sha1: None,
                    mtime: None,
                    ctime: None,
                    atime: None,
                    btime: None,
                    inode: None,
                    local_times: None,
                    ..Default::default()
                })
                .expect("sf");
            for (i, text) in ["Schöne Grüße", "Liebe Grüsse", "Viele Gruesse"]
                .iter()
                .enumerate()
            {
                w.add_artifact(&ArtifactRow {
                    description_id: d.id.clone(),
                    source_file_id: sf,
                    source_ref: format!("rowid:{i}"),
                    ts: None,
                    data: serde_json::json!({ "id": i.to_string(), "body": text }).to_string(),
                    error: None,
                    time_raw: None,
                    raw_values: None,
                    origin: None,
                    ..Default::default()
                })
                .expect("artifact");
            }
            w.finish(&[&d]).expect("finish");
            path
        };
        let count = |path: &Path, q: &str| -> i64 {
            crate::open_read_only(path)
                .expect("open")
                .query_row(
                    "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH ?1",
                    [q],
                    |r| r.get(0),
                )
                .expect("match")
        };
        let folded = make("fold.db", true);
        let plain = make("plain.db", false);
        let conn = crate::open_read_only(&folded).expect("open");
        assert!(crate::fold::search_folds(&conn));
        assert!(!crate::fold::search_folds(
            &crate::open_read_only(&plain).expect("open")
        ));
        for q in ["\"Grüße\"*", "\"Grüsse\"*", "\"Gruesse\"*"] {
            assert_eq!(count(&folded, q), 3, "{q}");
            assert_eq!(count(&plain, q), 1, "{q}");
        }
    }

    /// A map point carries the time named by `views.map.time` (when the photo was taken), not
    /// the primary time (when it was added); without that time the primary time stays.
    #[test]
    fn map_points_use_the_map_time() {
        let yaml = r#"
schema: 1
id: android/com.example.media/images
version: 1
app: { package: com.example.media, versions: [] }
platform: android
category: media
source: { kind: sqlite, path_glob: "a.db", query: "SELECT 1 AS id" }
fields:
  id: { from: id, type: string, key: true }
  added: { from: added, type: datetime, format: unix_ms, tz: utc }
  taken: { from: taken, type: datetime, format: unix_ms, tz: utc, nullable: true }
  lat: { from: lat, type: float }
  lon: { from: lon, type: float }
views: { timeline: [added, taken], map: { lat: lat, lon: lon, time: taken } }
fixtures: [fixtures/x/a.db]
ground_truth: [truth/x/t.jsonl]
"#;
        let d = flown6_catalog::parse_yaml(yaml).expect("yaml");
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("m.db");
        let w = CaseWriter::create(&path).expect("create");
        w.add_description(&d.id, 1, "abc", yaml).expect("desc");
        let sf = w
            .add_source_file(&SourceFileRow {
                path: "a.db".into(),
                size: 1,
                sha256: "s".into(),
                md5: "m".into(),
                sha1: None,
                mtime: Some(1),
                ctime: None,
                atime: None,
                btime: None,
                inode: None,
                local_times: None,
                ..Default::default()
            })
            .expect("sf");
        let added = 1_775_988_903_000_i64;
        for (n, taken) in [(1, Some("2026-04-12T10:15:00.250Z")), (2, None)] {
            let taken = taken.map_or("null".to_string(), |t| format!("\"{t}\""));
            w.add_artifact(&ArtifactRow {
                description_id: d.id.clone(),
                source_file_id: sf,
                source_ref: format!("rowid:{n}"),
                ts: Some(added * 1_000_000),
                data: format!(
                    r#"{{"id":"{n}","added":"2026-04-12T10:15:03Z","taken":{taken},"lat":0.5,"lon":0.5}}"#
                ),
                error: None,
                time_raw: None,
                raw_values: None,
                origin: None,
                ..Default::default()
            })
            .expect("artifact");
        }
        w.finish(&[&d]).expect("finish");
        let c = rusqlite::Connection::open(&path).expect("open");
        let t: Vec<i64> = c
            .prepare("SELECT t FROM locations ORDER BY artifact_id")
            .expect("q")
            .query_map([], |r| r.get(0))
            .expect("rows")
            .collect::<std::result::Result<_, _>>()
            .expect("t");
        assert_eq!(t, vec![1_775_988_900_250, added]);
    }

    /// Temporary data in files (too little memory) gives the same file as in memory.
    #[test]
    fn temp_store_does_not_change_the_file() {
        assert!(temp_in_memory(1 << 30, Some((16 << 30, 8 << 30))));
        assert!(!temp_in_memory(8 << 30, Some((16 << 30, 8 << 30))));
        assert!(temp_in_memory(u64::MAX, None));
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        write(&a, "2026-10-28T10:00:00Z");
        set_memory_probe(|| Some((1 << 30, 0)));
        // SQLite accepts the switch inside the writer's transaction (no temporary table yet).
        let w = CaseWriter::create(&dir.path().join("c.db")).expect("create");
        w.choose_temp_store();
        let mode: i64 = w
            .conn
            .query_row("PRAGMA temp_store", [], |r| r.get(0))
            .expect("mode");
        assert_eq!(mode, 1);
        drop(w);
        write(&b, "2026-10-28T10:00:00Z");
        *MEMORY_PROBE.write().unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(
            crate::file_sha256(&a).expect("h"),
            crate::file_sha256(&b).expect("h")
        );
    }

    /// Compacting goes through a copy next to the file, which replaces it: no free pages
    /// afterwards, nothing left over, same bytes every time.
    #[test]
    fn vacuum_into_a_copy_compacts_deterministically() {
        let dir = tempfile::tempdir().expect("tmp");
        let build = |name: &str| {
            let p = dir.path().join(name);
            let w = CaseWriter::create(&p).expect("create");
            w.conn
                .execute_batch(
                    "CREATE TABLE filler(x BLOB); \
                     INSERT INTO filler SELECT randomblob(0) || zeroblob(3000) FROM \
                       (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400) SELECT i FROM n); \
                     DROP TABLE filler; COMMIT; PRAGMA journal_mode = DELETE;",
                )
                .expect("fill");
            let free: i64 = w
                .conn
                .query_row("PRAGMA freelist_count", [], |r| r.get(0))
                .expect("free");
            assert!(free > 100, "{free}");
            w.vacuum_into_place().expect("vacuum");
            p
        };
        let a = build("a.db");
        let b = build("b.db");
        let c = Connection::open(&a).expect("open");
        let free: i64 = c
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .expect("free");
        assert_eq!(free, 0);
        let v: String = c
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .expect("meta");
        assert_eq!(v, SCHEMA_VERSION.to_string());
        drop(c);
        assert!(!dir.path().join("a.db.vacuum").exists());
        assert_eq!(
            crate::file_sha256(&a).expect("h"),
            crate::file_sha256(&b).expect("h")
        );
    }

    #[test]
    fn writes_views_fts_and_is_deterministic() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        write(&a, "2026-10-28T10:00:00Z");
        write(&b, "2026-10-28T10:00:00Z");
        assert_eq!(
            crate::file_sha256(&a).expect("h"),
            crate::file_sha256(&b).expect("h"),
            "byte-identisch"
        );
        let c = dir.path().join("c.db");
        write(&c, "2026-10-28T11:11:11Z");
        assert_ne!(
            crate::file_sha256(&a).expect("h"),
            crate::file_sha256(&c).expect("h")
        );
        assert_eq!(
            crate::content_hash(&a).expect("h"),
            crate::content_hash(&c).expect("h")
        );

        let conn = crate::open_read_only(&a).expect("open");
        let ts: String = conn
            .query_row(
                "SELECT timestamp FROM \"android.com_example_chat.messages\"",
                [],
                |r| r.get(0),
            )
            .expect("view");
        assert_eq!(ts, "1970-01-01T00:00:00.002Z");
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH '1970'",
                [],
                |r| r.get(0),
            )
            .expect("fts");
        assert_eq!(n, 1);
        assert!(!dir.path().join("a.db-wal").exists());
    }

    #[test]
    fn view_name_collisions_get_deterministic_suffix() {
        let mk = |id: &str| {
            flown6_catalog::parse_yaml(&YAML.replace("android/com.example.chat/messages", id))
                .expect("yaml")
        };
        let a = mk("android/com.example-chat/messages");
        let b = mk("android/com-example.chat/messages");
        let c = mk("android/com_example_chat/messages_2");
        assert_eq!(a.view_name(), b.view_name());
        let names = |ds: &[&Description]| {
            view_names(ds)
                .into_iter()
                .map(|(d, n)| (d.id.clone(), n))
                .collect::<Vec<_>>()
        };
        let one = names(&[&a, &b, &c]);
        let two = names(&[&c, &b, &a, &b]);
        assert_eq!(one, two, "independent of the order");
        assert_eq!(
            one,
            vec![
                (
                    b.id.clone(),
                    "android.com_example_chat.messages".to_string()
                ),
                (
                    a.id.clone(),
                    "android.com_example_chat.messages_3".to_string()
                ),
                (
                    c.id.clone(),
                    "android.com_example_chat.messages_2".to_string()
                ),
            ]
        );
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("v.db");
        let w = CaseWriter::create(&path).expect("create");
        w.finish(&[&a, &b, &c]).expect("finish");
        let conn = crate::open_read_only(&path).expect("open");
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'view'",
                [],
                |r| r.get(0),
            )
            .expect("views");
        assert_eq!(n, 3);
    }

    #[test]
    fn view_sql_escapes_quote_in_field_name() {
        // The schema allows only [a-z0-9_]; the escape is defence, hence set the field directly.
        let mut d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let f = d.fields.get("id").expect("id").clone();
        d.fields.insert("it's".into(), f);
        assert!(d.fields.contains_key("it's"));
        let conn = rusqlite::Connection::open_in_memory().expect("mem");
        conn.execute_batch(
            "CREATE TABLE artifacts (id INTEGER, ts INTEGER, source_file_id INTEGER, source_ref TEXT, error TEXT, data TEXT, description_id TEXT);",
        )
        .expect("table");
        conn.execute(
            "INSERT INTO artifacts VALUES (1, 0, 1, 'r', NULL, ?1, ?2)",
            rusqlite::params![r#"{"it's":"ja"}"#, d.id],
        )
        .expect("insert");
        conn.execute_batch(&view_sql(&d)).expect("view");
        let v: String = conn
            .query_row(
                &format!("SELECT \"it's\" FROM \"{}\"", d.view_name()),
                [],
                |r| r.get(0),
            )
            .expect("select");
        assert_eq!(v, "ja");
    }

    fn sf(w: &CaseWriter, path: &str) -> i64 {
        w.add_source_file(&SourceFileRow {
            path: path.into(),
            size: 1,
            sha256: "s".into(),
            md5: "m".into(),
            sha1: None,
            mtime: None,
            ctime: None,
            atime: None,
            btime: None,
            inode: None,
            local_times: None,
            ..Default::default()
        })
        .expect("sf")
    }

    fn art(d: &str, sf: i64, source_ref: &str) -> ArtifactRow {
        ArtifactRow {
            description_id: d.into(),
            source_file_id: sf,
            source_ref: source_ref.into(),
            ts: None,
            data: "{}".into(),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        }
    }

    #[test]
    fn record_keys_are_numbered_and_match_legacy_computation() {
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("k.db");
        let w = CaseWriter::create(&path).expect("create");
        w.add_description(&d.id, 1, "abc", YAML).expect("desc");
        let a = sf(&w, "data/a.db");
        let b = sf(&w, "data/b.db");
        let rows = [
            (a, "rowid:1"),
            (a, "rowid:1"),
            (b, "rowid:1"),
            (a, "rowid:2"),
            (a, "rowid:1"),
        ];
        w.add_media(&MediaRow {
            sha256: "c".repeat(64),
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
        for (f, r) in rows {
            let id = w.add_artifact(&art(&d.id, f, r)).expect("artifact");
            w.link_media_via(id, &"c".repeat(64), "media", Some((MediaMatch::Name, 3)))
                .expect("link");
        }
        w.finish(&[&d]).expect("finish");
        let conn = crate::open_read_only(&path).expect("open");
        let keys: Vec<String> = conn
            .prepare("SELECT record_key FROM artifacts ORDER BY id")
            .expect("prep")
            .query_map([], |r| r.get(0))
            .expect("q")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        let ka = crate::record_key(&d.id, "data/a.db", "rowid:1");
        assert_eq!(ka.len(), 32);
        assert_eq!(
            keys,
            vec![
                ka.clone(),
                format!("{ka}.2"),
                crate::record_key(&d.id, "data/b.db", "rowid:1"),
                crate::record_key(&d.id, "data/a.db", "rowid:2"),
                format!("{ka}.3"),
            ]
        );
        let (m, n): (String, i64) = conn
            .query_row(
                "SELECT match_method, match_candidates FROM artifact_media LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("media");
        assert_eq!((m.as_str(), n), ("name", 3));

        // The same as a case file before schema 4: keys are created on read, numbered the same way.
        let old = dir.path().join("old.db");
        {
            let c = Connection::open(&old).expect("old");
            c.execute_batch("PRAGMA foreign_keys = OFF;").expect("fk");
            for m in &MIGRATIONS[..3] {
                c.execute_batch(m).expect("migration");
            }
            c.execute_batch(&format!(
                "INSERT INTO meta VALUES ('schema_version', '3'); INSERT INTO descriptions VALUES ('{}', 1, 'abc', '');\
                 INSERT INTO source_files(id, path, size, sha256, md5) VALUES ({a}, 'data/a.db', 1, 's', 'm'), ({b}, 'data/b.db', 1, 's', 'm');",
                d.id
            ))
            .expect("rows");
            for (f, r) in rows {
                c.execute(
                    "INSERT INTO artifacts(description_id, source_file_id, source_ref, data) VALUES (?1, ?2, ?3, '{}')",
                    params![d.id, f, r],
                )
                .expect("artifact");
            }
            c.execute(
                "INSERT INTO artifact_media(artifact_id, media_sha256, field) VALUES (1, 'c', 'media')",
                [],
            )
            .expect("link");
        }
        let hash_before = crate::file_sha256(&old).expect("hash");
        let conn = crate::open_read_only(&old).expect("open old");
        let legacy: Vec<(i64, String, Option<String>)> = conn
            .prepare("SELECT a.id, a.record_key, a.time_raw FROM artifacts a JOIN source_files s ON s.id = a.source_file_id ORDER BY a.rowid")
            .expect("prep")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("q")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        assert_eq!(legacy.iter().map(|x| x.1.clone()).collect::<Vec<_>>(), keys);
        assert!(legacy.iter().all(|x| x.2.is_none()));
        let m: Option<String> = conn
            .query_row(
                "SELECT am.match_method FROM artifact_media am ORDER BY am.rowid",
                [],
                |r| r.get(0),
            )
            .expect("media");
        assert_eq!(m, None);
        let id: i64 = conn
            .query_row(
                "SELECT id FROM artifacts WHERE record_key = ?1",
                [format!("{ka}.3")],
                |r| r.get(0),
            )
            .expect("lookup");
        assert_eq!(id, 5);
        drop(conn);
        crate::content_hash(&old).expect("content hash");
        assert_eq!(
            crate::file_sha256(&old).expect("hash"),
            hash_before,
            "unchanged"
        );
    }
}
