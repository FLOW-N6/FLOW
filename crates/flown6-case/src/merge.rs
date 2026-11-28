//! Several images in one case: merges case files into a new case file (the
//! source case files stay unchanged).
//!
//! - Each source gets a name; its paths are under `<name>/…`. This keeps every file
//!   unique, the file system view shows one root per source, and the "Source" filter
//!   works via the path (`meta.sources`).
//! - `record_key` is computed from the new path (the same database on two devices gives two
//!   records). Tags, comments and bookmarks from the sources' sidecars are carried over to the
//!   new keys.
//! - Description files: the same ID with the same content once; with different versions
//!   the higher version applies (note in the result).
//! - Media (with thumbnail and perceptual hash) once per SHA-256.
//! - Derived structures, views and full-text index are created anew as in `flowN6 run`.

use crate::notes::{Notes, record_key_of};
use crate::writer::{ArtifactRow, CaseWriter, MediaMatch, MediaRow, SourceFileRow};
use crate::{CaseError, Result, with_suffix};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// A source of the merged case.
pub struct Source {
    pub name: String,
    pub case: PathBuf,
}

#[derive(Debug, Default, Serialize)]
pub struct MergeReport {
    pub sources: Vec<serde_json::Value>,
    pub artifacts: i64,
    pub source_files: i64,
    pub media: i64,
    pub annotations: i64,
    pub warnings: Vec<String>,
}

/// Name of a source as a path component: without `/`, `\` and control characters, not empty.
pub fn source_prefix(name: &str) -> Result<String> {
    let p: String = name
        .trim()
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    if p.is_empty() || p == "." || p == ".." {
        return Err(CaseError::Other(format!("Invalid source name: “{name}”")));
    }
    Ok(p)
}

fn row_opt<T: rusqlite::types::FromSql>(
    r: &rusqlite::Row,
    i: usize,
) -> rusqlite::Result<Option<T>> {
    r.get(i)
}

/// Do both paths point to the same file? Compared resolved (`..`, symlinks), so that a
/// differently written destination does not replace a source; a path that does not exist is not a source.
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Does the table or column exist in the case file (older schemas)?
fn has_table(c: &Connection, table: &str) -> bool {
    crate::table_exists(c, "main", table).unwrap_or(false)
}

fn has_column(c: &Connection, table: &str, column: &str) -> bool {
    c.query_row(
        "SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2",
        [table, column],
        |_| Ok(()),
    )
    .is_ok()
}

/// Merges the case files. Written to `<out>.partial`; only the finished
/// case file replaces `out` by rename. An error leaves no half case file at the destination.
pub fn merge(
    sources: &[Source],
    out: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<MergeReport> {
    if sources.len() < 2 {
        return Err(CaseError::Other("Merge at least two case files".into()));
    }
    let mut prefixes = std::collections::HashSet::new();
    for s in sources {
        if !prefixes.insert(source_prefix(&s.name)?) {
            return Err(CaseError::Other(format!("Duplicate name: “{}”", s.name)));
        }
        if same_file(&s.case, out) {
            return Err(CaseError::Other(
                "The destination must not be one of the sources".into(),
            ));
        }
    }
    let tmp = with_suffix(out, ".partial");
    let r = merge_into(sources, out, &tmp, progress);
    if r.is_err() {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(with_suffix(&tmp, suffix));
        }
    }
    r
}

fn merge_into(
    sources: &[Source],
    out: &Path,
    tmp: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<MergeReport> {
    let mut report = MergeReport::default();
    // Description files: highest version per ID.
    let mut descs: BTreeMap<String, (i64, String, String)> = BTreeMap::new();
    // Description files of every source, to keep those that lose against another version.
    let mut per_source: Vec<Vec<(String, i64, String, String)>> = vec![];
    // Folding of German spellings in the full text (opt-in, [`crate::fold`]): kept if a source
    // has it, so that a search in the merged case finds what it found in that source.
    let mut fts_fold = false;
    for s in sources {
        let c = crate::open_read_only(&s.case)?;
        fts_fold |= crate::fold::search_folds(&c);
        let mut st = c.prepare("SELECT id, version, sha256, yaml FROM descriptions ORDER BY id")?;
        let mut rows = st.query([])?;
        let mut own = vec![];
        while let Some(r) = rows.next()? {
            let (id, v, sha, yaml): (String, i64, String, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            own.push((id.clone(), v, sha.clone(), yaml.clone()));
            match descs.get(&id) {
                Some((ov, osha, _)) if osha == &sha || *ov >= v => {
                    if osha != &sha {
                        report
                            .warnings
                            .push(format!("{id}: different versions, v{ov} applies"));
                    }
                }
                Some((ov, _, _)) => {
                    report
                        .warnings
                        .push(format!("{id}: different versions, v{v} instead of v{ov}"));
                    descs.insert(id, (v, sha, yaml));
                }
                None => {
                    descs.insert(id, (v, sha, yaml));
                }
            }
        }
        per_source.push(own);
    }
    let w = CaseWriter::create_with(
        tmp,
        crate::WriterOptions {
            fts_fold,
            ..Default::default()
        },
    )?;
    for (id, (v, sha, yaml)) in &descs {
        w.add_description(id, *v as u32, sha, yaml)?;
    }
    let mut hash_algos: Option<String> = None;
    // Annotations per source: old key → new key.
    let mut moves: Vec<(PathBuf, HashMap<String, String>, String)> = vec![];
    for (si, s) in sources.iter().enumerate() {
        let prefix = source_prefix(&s.name)?;
        progress(&format!("Source “{}” …", s.name));
        // Provenance: the records of this source were produced by its own description files. Where
        // the table `descriptions` holds another version of one (same ID), the one that produced
        // them is kept here in full (ID, version, SHA-256, YAML).
        let superseded: Vec<serde_json::Value> = per_source
            .get(si)
            .into_iter()
            .flatten()
            .filter(|(id, _, sha, _)| descs.get(id).is_some_and(|(_, ksha, _)| ksha != sha))
            .map(|(id, v, sha, yaml)| {
                serde_json::json!({ "id": id, "version": v, "sha256": sha, "yaml": yaml })
            })
            .collect();
        let c = crate::open_read_only(&s.case)?;
        let meta = |k: &str| -> Option<String> {
            c.query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get(0))
                .optional()
                .ok()
                .flatten()
        };
        if hash_algos.is_none() {
            hash_algos = meta("hash_algos");
        }
        let case_sha = crate::file_sha256(&s.case)?;
        report.sources.push(serde_json::json!({
            "name": s.name,
            "prefix": prefix,
            "caseSha256": case_sha,
            "imageKind": meta("image_kind"),
            "imageHash": meta("image_hash"),
            "imageStoredHashes": meta("image_stored_hashes")
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()),
            "engineVersion": meta("engine_version"),
            "catalogCommit": meta("catalog_commit"),
            "catalogContentHash": meta("catalog_content_hash"),
            "createdAt": meta("created_at"),
            "systems": meta("systems"),
        }));
        if !superseded.is_empty()
            && let Some(o) = report.sources.last_mut().and_then(|x| x.as_object_mut())
        {
            o.insert("descriptions".into(), serde_json::Value::Array(superseded));
        }
        // Source files
        let mut ids: HashMap<i64, i64> = HashMap::new();
        {
            // `sha1` exists from schema 2 on.
            let sha1 = if has_column(&c, "source_files", "sha1") {
                "sha1"
            } else {
                "NULL"
            };
            // `local_times` exists from schema 11 on.
            let local = if has_column(&c, "source_files", "local_times") {
                "local_times"
            } else {
                "NULL"
            };
            // Milliseconds, `$FILE_NAME` times and hash notes exist from schema 12 on.
            let v12 = if has_column(&c, "source_files", "hash_note") {
                "mtime_ms, ctime_ms, atime_ms, btime_ms, fn_mtime, fn_ctime, fn_atime, fn_btime, hash_note, hashed_bytes"
            } else {
                "NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL"
            };
            let mut st = c.prepare(&format!(
                "SELECT id, path, size, sha256, md5, {sha1}, mtime, ctime, atime, btime, inode, {local}, {v12} FROM source_files ORDER BY id"
            ))?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let old: i64 = r.get(0)?;
                let path: String = r.get(1)?;
                let new = w.add_source_file(&SourceFileRow {
                    path: format!("{prefix}/{path}"),
                    size: r.get::<_, i64>(2)?.max(0) as u64,
                    sha256: r.get(3)?,
                    md5: r.get(4)?,
                    sha1: row_opt(r, 5)?,
                    mtime: row_opt(r, 6)?,
                    ctime: row_opt(r, 7)?,
                    atime: row_opt(r, 8)?,
                    btime: row_opt(r, 9)?,
                    inode: row_opt(r, 10)?,
                    local_times: row_opt(r, 11)?,
                    times_ms: [
                        row_opt(r, 12)?,
                        row_opt(r, 13)?,
                        row_opt(r, 14)?,
                        row_opt(r, 15)?,
                    ],
                    fn_times: [
                        row_opt(r, 16)?,
                        row_opt(r, 17)?,
                        row_opt(r, 18)?,
                        row_opt(r, 19)?,
                    ],
                    hash_note: row_opt(r, 20)?,
                    hashed_bytes: row_opt::<i64>(r, 21)?.map(|b| b.max(0) as u64),
                })?;
                ids.insert(old, new);
                report.source_files += 1;
            }
        }
        // Media (once per SHA-256)
        {
            let has_perceptual = has_table(&c, "perceptual");
            let has_frames = has_table(&c, "video_frames");
            let sha1 = if has_column(&c, "media", "sha1") {
                "sha1"
            } else {
                "NULL"
            };
            let mut st = c.prepare(&format!(
                "SELECT sha256, md5, {sha1}, mime, size, source_file_id, offset, length, thumb FROM media ORDER BY sha256"
            ))?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let sha: String = r.get(0)?;
                if w.has_media(&sha)? {
                    continue;
                }
                let perceptual = if has_perceptual {
                    c.prepare_cached(
                        "SELECT pdq, dihedral, quality, color FROM perceptual WHERE sha256 = ?1",
                    )?
                    .query_row([&sha], |x| {
                        let dihedral: String = x.get(1)?;
                        Ok(crate::pdq::Perceptual {
                            pdq: x.get(0)?,
                            dihedral: dihedral.split(',').map(str::to_string).collect(),
                            quality: x.get::<_, i64>(2)?.clamp(0, 100) as u8,
                            color: x.get(3)?,
                        })
                    })
                    .optional()?
                } else {
                    None
                };
                let sf: Option<i64> = r.get(5)?;
                let sha_key = sha.clone();
                w.add_media(&MediaRow {
                    sha256: sha,
                    md5: r.get(1)?,
                    sha1: row_opt(r, 2)?,
                    mime: row_opt(r, 3)?,
                    size: r.get::<_, i64>(4)?.max(0) as u64,
                    source_file_id: sf.and_then(|x| ids.get(&x).copied()),
                    offset: row_opt(r, 6)?,
                    length: row_opt(r, 7)?,
                    thumb: row_opt(r, 8)?,
                    perceptual,
                })?;
                if has_frames {
                    let mut fs = c.prepare_cached(
                        "SELECT t_ms, jpeg FROM video_frames WHERE sha256 = ?1 ORDER BY idx",
                    )?;
                    let frames = fs
                        .query_map([&sha_key], |x| {
                            Ok(crate::thumb::VideoFrame {
                                t_ms: x.get(0)?,
                                jpeg: x.get(1)?,
                            })
                        })?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    w.add_video_frames(&sha_key, &frames)?;
                }
                report.media += 1;
            }
        }
        // Artifacts and media references
        let mut keys: HashMap<String, String> = HashMap::new();
        // Only a sidecar with annotations needs the keys; without it, with millions of
        // records, hundreds of MB would sit unused in memory.
        let sidecar = crate::store::default_notes(&s.case);
        let want_keys = sidecar.is_file();
        let mut aids: HashMap<i64, i64> = HashMap::new();
        {
            // `raw_values` and `origin` exist from schema 11 on.
            let raw = if has_column(&c, "artifacts", "raw_values") {
                "raw_values, origin"
            } else {
                "NULL, NULL"
            };
            // `local_times` and `ts_field` exist from schema 12 on.
            let v12 = if has_column(&c, "artifacts", "ts_field") {
                "local_times, ts_field"
            } else {
                "NULL, NULL"
            };
            let mut st = c.prepare(&format!(
                "SELECT id, description_id, source_file_id, source_ref, ts, data, error, time_raw, record_key, {raw}, {v12} FROM artifacts ORDER BY id",
            ))?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let old: i64 = r.get(0)?;
                let sf: i64 = r.get(2)?;
                let Some(&new_sf) = ids.get(&sf) else {
                    continue;
                };
                let new = w.add_artifact(&ArtifactRow {
                    description_id: r.get(1)?,
                    source_file_id: new_sf,
                    source_ref: r.get(3)?,
                    ts: r.get(4)?,
                    data: r.get(5)?,
                    error: r.get(6)?,
                    time_raw: row_opt(r, 7)?,
                    raw_values: row_opt(r, 9)?,
                    origin: row_opt(r, 10)?,
                    local_times: row_opt(r, 11)?,
                    ts_field: row_opt(r, 12)?,
                })?;
                aids.insert(old, new);
                if want_keys && let Some(k) = row_opt::<String>(r, 8)? {
                    keys.insert(k, String::new());
                }
                report.artifacts += 1;
            }
        }
        {
            let mut st = c.prepare(
                "SELECT artifact_id, media_sha256, field, match_method, match_candidates FROM artifact_media ORDER BY rowid",
            )?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let a: i64 = r.get(0)?;
                let Some(&na) = aids.get(&a) else { continue };
                let sha: String = r.get(1)?;
                let field: String = r.get(2)?;
                let method: Option<String> = r.get(3)?;
                let n: Option<i64> = r.get(4)?;
                let m = method.as_deref().and_then(|m| match m {
                    "exact" => Some(MediaMatch::Exact),
                    "ancestor" => Some(MediaMatch::Ancestor),
                    "name" => Some(MediaMatch::Name),
                    _ => None,
                });
                w.link_media_via(
                    na,
                    &sha,
                    &field,
                    m.map(|m| (m, n.unwrap_or(1).max(0) as u32)),
                )?;
            }
        }
        // `description_files` exists from schema 3 on.
        if has_table(&c, "description_files") {
            let mut st = c.prepare(
                "SELECT description_id, source_file_id, variant, uncovered, detail FROM description_files ORDER BY rowid",
            )?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let sf: i64 = r.get(1)?;
                let Some(&nsf) = ids.get(&sf) else { continue };
                let d: String = r.get(0)?;
                let variant: Option<String> = r.get(2)?;
                let uncovered: i64 = r.get(3)?;
                let detail: Option<String> = r.get(4)?;
                w.add_description_file(
                    &d,
                    nsf,
                    variant.as_deref(),
                    uncovered != 0,
                    detail.as_deref(),
                )?;
            }
        }
        // Look up new keys (the writer computes them from the new path).
        if !keys.is_empty() {
            let mut st = w
                .conn_for_merge()
                .prepare("SELECT record_key FROM artifacts WHERE id = ?1")?;
            let mut st_old =
                c.prepare("SELECT id, record_key FROM artifacts WHERE record_key IS NOT NULL")?;
            let mut rows = st_old.query([])?;
            while let Some(r) = rows.next()? {
                let old_id: i64 = r.get(0)?;
                let old_key: String = r.get(1)?;
                if let Some(&nid) = aids.get(&old_id)
                    && let Some(nk) = st
                        .query_row([nid], |x| x.get::<_, Option<String>>(0))
                        .optional()?
                        .flatten()
                {
                    keys.insert(old_key, nk);
                }
            }
        }
        if want_keys {
            moves.push((sidecar, keys, prefix));
        }
    }
    w.set_meta("hash_algos", hash_algos.as_deref().unwrap_or("sha256"))?;
    w.set_meta("perceptual_version", crate::pdq::VERSION)?;
    w.set_meta("image_kind", "merge")?;
    w.set_meta(
        "sources",
        &serde_json::to_string(&report.sources).unwrap_or_default(),
    )?;
    w.set_meta("engine_version", env!("CARGO_PKG_VERSION"))?;
    progress("Finishing: indexes, derived structures, full-text index …");
    let mut parsed: Vec<flown6_catalog::Description> = vec![];
    for (id, (_, _, yaml)) in &descs {
        match flown6_catalog::parse_yaml(yaml) {
            Ok(d) => parsed.push(d),
            // Without a description no typed view and no derived structures for it.
            Err(_) => report.warnings.push(format!(
                "{id}: embedded description file does not parse; without view, conversations, timeline and map"
            )),
        }
    }
    let refs: Vec<&flown6_catalog::Description> = parsed.iter().collect();
    w.finish_with(&refs, &mut |m| progress(m))?;
    // Stale journals of a replaced case file are dropped, then the finished one replaces the destination.
    for suffix in ["-wal", "-shm", "-journal"] {
        let p = with_suffix(out, suffix);
        if p.exists() {
            std::fs::remove_file(&p)?;
        }
    }
    std::fs::rename(tmp, out)?;
    // Annotations into the sidecar of the new case
    if !moves.is_empty() {
        progress("Carrying over tags, comments and bookmarks …");
        let target = Notes::open_unbound(&crate::store::default_notes(out))?;
        target.bind(&crate::file_sha256(out)?)?;
        for (sidecar, keys, prefix) in &moves {
            report.annotations += target.import_annotations(sidecar, keys, prefix)?;
        }
    }
    Ok(report)
}

impl Notes {
    /// Takes over tags, comments and bookmarks of another sidecar; `r:` targets via `keys`
    /// (old → new key), `t:<description>|<thread>` with the source in the thread
    /// ([`crate::derived::merged_thread`]). Returns the number of entries newly taken over.
    ///
    /// Idempotent: a second import of the same sidecar (e.g. `fall add` retried after it
    /// failed or was killed before saving `fall.json`) adds nothing. Tags match by name, tag
    /// assignments by target and tag, comments by target, text, author and creation time
    /// (taken over from the source), bookmarks are assignments of the bookmark tag. Log
    /// entries are written only for what is actually added. `fall add` therefore imports
    /// first and saves `fall.json` afterwards: an interruption in between leaves the exhibit
    /// out of the case, the retry imports again without doubling anything (the other order
    /// could leave an exhibit without its annotations).
    ///
    /// Set-based: the mapped rows go into temporary tables, then a few `INSERT … SELECT`
    /// statements in one transaction (tens of thousands of assignments in about a second).
    pub fn import_annotations(
        &self,
        sidecar: &Path,
        keys: &HashMap<String, String>,
        source: &str,
    ) -> Result<i64> {
        let src = Connection::open_with_flags(sidecar, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        crate::untrusted_schema(&src)?;
        let map = |t: &str| -> Option<String> {
            match record_key_of(t) {
                Some(k) => keys
                    .get(k)
                    .filter(|n| !n.is_empty())
                    .map(|n| format!("r:{n}")),
                None => t.strip_prefix("t:").map(|rest| match rest.split_once('|') {
                    Some((d, thread)) => {
                        format!("t:{d}|{}", crate::derived::merged_thread(source, thread))
                    }
                    None => t.to_string(),
                }),
            }
        };
        // Tags by name (created before the bulk transaction; a handful).
        let mut tag_ids: HashMap<i64, i64> = HashMap::new();
        {
            let mut by_name: HashMap<String, i64> =
                self.tags()?.into_iter().map(|t| (t.name, t.id)).collect();
            let mut st = src.prepare("SELECT id, name, color, author FROM tags ORDER BY id")?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let (id, name, color, author): (i64, String, String, String) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                let new = match by_name.get(&name) {
                    Some(&x) => x,
                    None => {
                        let x = self.create_tag(&name, &color, &author)?.id;
                        by_name.insert(name, x);
                        x
                    }
                };
                tag_ids.insert(id, new);
            }
        }
        // Older sidecars do not know `notes.tag_id` yet (ADR 0046): then the comment tag.
        let tagged = src
            .prepare("SELECT 1 FROM pragma_table_info('notes') WHERE name = 'tag_id'")?
            .exists([])?;
        let untagged_author: Option<String> = src
            .query_row(
                if tagged {
                    "SELECT author FROM notes WHERE tag_id IS NULL OR tag_id NOT IN (SELECT id FROM tags) ORDER BY id LIMIT 1"
                } else {
                    "SELECT author FROM notes ORDER BY id LIMIT 1"
                },
                [],
                |r| r.get(0),
            )
            .optional()?;
        let comment_tag = match &untagged_author {
            Some(a) => Some(self.comment_tag(a)?),
            None => None,
        };
        let bookmark_author: Option<String> = src
            .query_row("SELECT author FROM bookmarks LIMIT 1", [], |r| r.get(0))
            .optional()?;
        let bookmark_tag = match &bookmark_author {
            Some(a) => Some(self.bookmark_tag(a)?),
            None => None,
        };

        let now = crate::notes::now_ms();
        let tx = self.conn().unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS import_links (target TEXT NOT NULL, tag_id INTEGER NOT NULL, author TEXT NOT NULL, created_at INTEGER NOT NULL);
             CREATE TEMP TABLE IF NOT EXISTS import_notes (target TEXT NOT NULL, text TEXT NOT NULL, author TEXT NOT NULL, created_at INTEGER NOT NULL, tag_id INTEGER NOT NULL);
             DELETE FROM temp.import_links;
             DELETE FROM temp.import_notes;",
        )?;
        {
            let mut link = tx.prepare(
                "INSERT INTO temp.import_links (target, tag_id, author, created_at) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut note = tx.prepare(
                "INSERT INTO temp.import_notes (target, text, author, created_at, tag_id) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            let mut st = src.prepare(
                "SELECT target, tag_id, author, created_at FROM tag_links ORDER BY rowid",
            )?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let (t, tag, author, at): (String, i64, String, i64) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                if let (Some(nt), Some(&ntag)) = (map(&t), tag_ids.get(&tag)) {
                    link.execute(params![nt, ntag, author, at])?;
                }
            }
            // A comment hangs on a tag assignment (ADR 0046): it is created along if missing.
            let mut st = src.prepare(if tagged {
                "SELECT target, text, author, created_at, tag_id FROM notes ORDER BY id"
            } else {
                "SELECT target, text, author, created_at, NULL FROM notes ORDER BY id"
            })?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                let (t, text, author, at, tag): (String, String, String, i64, Option<i64>) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
                let ntag = tag.and_then(|id| tag_ids.get(&id).copied()).or(comment_tag);
                if let (Some(nt), Some(ntag)) = (map(&t), ntag) {
                    link.execute(params![nt, ntag, author, at])?;
                    note.execute(params![nt, text, author, at, ntag])?;
                }
            }
            if let Some(bm) = bookmark_tag {
                let mut st =
                    src.prepare("SELECT target, author, created_at FROM bookmarks ORDER BY rowid")?;
                let mut rows = st.query([])?;
                while let Some(r) = rows.next()? {
                    let (t, author, at): (String, String, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
                    if let Some(nt) = map(&t) {
                        link.execute(params![nt, bm, author, at])?;
                    }
                }
            }
        }
        // Only what is new: drop what the sidecar already has (index lookups each), then log
        // and insert. Several equal assignments in the import: the first one wins.
        tx.execute_batch(
            "DELETE FROM temp.import_links WHERE EXISTS (SELECT 1 FROM main.tag_links l WHERE l.target = import_links.target AND l.tag_id = import_links.tag_id);
             DELETE FROM temp.import_notes WHERE EXISTS (SELECT 1 FROM main.notes n WHERE n.target = import_notes.target AND n.text = import_notes.text AND n.author = import_notes.author AND n.created_at = import_notes.created_at);",
        )?;
        tx.execute(
            "INSERT INTO main.activity (at, author, action, target, detail) \
             SELECT ?1, i.author, 'tag.set', i.target, t.name \
             FROM (SELECT target, tag_id, author, min(rowid) AS first FROM temp.import_links GROUP BY target, tag_id) i \
             LEFT JOIN main.tags t ON t.id = i.tag_id ORDER BY i.first",
            [now],
        )?;
        let mut n = tx.execute(
            "INSERT OR IGNORE INTO main.tag_links (target, tag_id, author, created_at) \
             SELECT target, tag_id, author, created_at FROM temp.import_links ORDER BY rowid",
            [],
        )? as i64;
        tx.execute(
            "INSERT INTO main.activity (at, author, action, target, detail) \
             SELECT ?1, i.author, 'note.add', i.target, '[' || coalesce(t.name, '') || '] ' || substr(i.text, 1, 200) \
             FROM temp.import_notes i LEFT JOIN main.tags t ON t.id = i.tag_id ORDER BY i.rowid",
            [now],
        )?;
        n += tx.execute(
            "INSERT INTO main.notes (target, text, author, created_at, tag_id) \
             SELECT target, text, author, created_at, tag_id FROM temp.import_notes ORDER BY rowid",
            [],
        )? as i64;
        tx.execute_batch("DELETE FROM temp.import_links; DELETE FROM temp.import_notes;")?;
        tx.commit()?;
        // AI enrichment (ADR 0071): content-addressed, only the text references are mapped.
        n += crate::enrich::import(self.conn(), sidecar, keys)?;
        self.log(
            "flowN6 merge",
            "merge.import",
            Some(source),
            Some(&format!("{n} annotations from {}", sidecar.display())),
        )?;
        Ok(n)
    }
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

    fn small_case(path: &Path, source_ref: &str) {
        let d = flown6_catalog::parse_yaml(YAML).expect("yaml");
        let w = CaseWriter::create(path).expect("create");
        w.add_description(&d.id, 1, "abc", YAML).expect("desc");
        let sf = w
            .add_source_file(&SourceFileRow {
                path: "data/a.db".into(),
                size: 1,
                sha256: "s".into(),
                md5: String::new(),
                sha1: None,
                mtime: Some(1),
                ctime: None,
                atime: None,
                btime: None,
                inode: None,
                local_times: Some("mtime".into()),
                times_ms: [Some(1_123), None, None, None],
                fn_times: [None, Some(2_000), None, None],
                hash_note: Some("partial: implausible size".into()),
                hashed_bytes: Some(1),
            })
            .expect("sf");
        w.add_artifact(&ArtifactRow {
            description_id: d.id.clone(),
            source_file_id: sf,
            source_ref: source_ref.into(),
            ts: None,
            data: r#"{"id":"1"}"#.into(),
            error: None,
            time_raw: None,
            raw_values: Some(r#"{"id":1}"#.into()),
            origin: Some("wal".into()),
            local_times: Some("timestamp".into()),
            ts_field: Some("timestamp".into()),
        })
        .expect("artifact");
        w.finish(&[&d]).expect("finish");
    }

    fn src(name: &str, case: &Path) -> Source {
        Source {
            name: name.into(),
            case: case.to_path_buf(),
        }
    }

    /// Schema 11 (ADR 0088): raw values, origin and local times survive merging; a source
    /// without the columns (older schema) gives NULL.
    #[test]
    fn merge_carries_raw_values_origin_and_local_times() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        small_case(&a, "rowid:1");
        small_case(&b, "rowid:2");
        Connection::open(&b)
            .expect("b")
            .execute_batch(
                "ALTER TABLE artifacts DROP COLUMN raw_values; ALTER TABLE artifacts DROP COLUMN origin; \
                 ALTER TABLE source_files DROP COLUMN local_times;",
            )
            .expect("older schema");
        let out = dir.path().join("m.db");
        merge(&[src("A", &a), src("B", &b)], &out, &mut |_| {}).expect("merge");
        let c = Connection::open(&out).expect("open");
        let rows: Vec<(Option<String>, Option<String>, Option<String>)> = c
            .prepare(
                "SELECT a.raw_values, a.origin, s.local_times FROM artifacts a \
                 JOIN source_files s ON s.id = a.source_file_id ORDER BY a.id",
            )
            .expect("prep")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("q")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        assert_eq!(
            rows,
            vec![
                (
                    Some(r#"{"id":1}"#.to_string()),
                    Some("wal".to_string()),
                    Some("mtime".to_string())
                ),
                (None, None, None)
            ]
        );
    }

    /// A source whose full text folds German spellings (opt-in, [`crate::fold`]) passes it on;
    /// plain sources give a plain merged case.
    #[test]
    fn merge_keeps_full_text_folding_of_a_source() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        small_case(&a, "rowid:1");
        small_case(&b, "rowid:2");
        let plain = dir.path().join("plain.db");
        merge(&[src("A", &a), src("B", &b)], &plain, &mut |_| {}).expect("merge");
        assert!(!crate::fold::search_folds(
            &crate::open_read_only(&plain).expect("open")
        ));
        // `b` gets a folding full-text table, as `flowN6 run --fts-fold` writes it.
        let c = Connection::open(&b).expect("b");
        crate::fold::install(&c).expect("tokenizer");
        c.execute_batch(
            "UPDATE artifacts SET data = '{\"id\":\"Grüße\"}'; DROP TABLE artifacts_fts; \
             CREATE VIRTUAL TABLE artifacts_fts USING fts5(data, content='artifacts', \
             content_rowid='id', tokenize='flown6_fold'); \
             INSERT INTO artifacts_fts(artifacts_fts) VALUES ('rebuild');",
        )
        .expect("fold b");
        drop(c);
        let out = dir.path().join("m.db");
        merge(&[src("A", &a), src("B", &b)], &out, &mut |_| {}).expect("merge");
        let c = crate::open_read_only(&out).expect("open");
        assert!(crate::fold::search_folds(&c));
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM artifacts_fts WHERE artifacts_fts MATCH '\"gruesse\"'",
                [],
                |r| r.get(0),
            )
            .expect("match");
        assert_eq!(n, 1);
    }

    /// Schema 12 (ADR 0088 addendum): local field times, the fallback time field, file times in
    /// milliseconds, `$FILE_NAME` times and hash notes survive merging; older sources give NULL.
    #[test]
    fn merge_carries_schema_12_columns() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        small_case(&a, "rowid:1");
        small_case(&b, "rowid:2");
        let mut drop = String::new();
        for c in ["local_times", "ts_field"] {
            drop += &format!("ALTER TABLE artifacts DROP COLUMN {c};");
        }
        for c in [
            "mtime_ms",
            "ctime_ms",
            "atime_ms",
            "btime_ms",
            "fn_mtime",
            "fn_ctime",
            "fn_atime",
            "fn_btime",
            "hash_note",
            "hashed_bytes",
        ] {
            drop += &format!("ALTER TABLE source_files DROP COLUMN {c};");
        }
        Connection::open(&b)
            .expect("b")
            .execute_batch(&drop)
            .expect("older schema");
        let out = dir.path().join("m.db");
        merge(&[src("A", &a), src("B", &b)], &out, &mut |_| {}).expect("merge");
        let c = Connection::open(&out).expect("open");
        type Row = (
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<i64>,
            Option<String>,
            Option<i64>,
        );
        let rows: Vec<Row> = c
            .prepare(
                "SELECT a.local_times, a.ts_field, s.mtime_ms, s.fn_ctime, s.hash_note, s.hashed_bytes \
                 FROM artifacts a JOIN source_files s ON s.id = a.source_file_id ORDER BY a.id",
            )
            .expect("prep")
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .expect("q")
            .collect::<std::result::Result<_, _>>()
            .expect("rows");
        assert_eq!(
            rows,
            vec![
                (
                    Some("timestamp".to_string()),
                    Some("timestamp".to_string()),
                    Some(1_123),
                    Some(2_000),
                    Some("partial: implausible size".to_string()),
                    Some(1)
                ),
                (None, None, None, None, None, None)
            ]
        );
    }

    #[test]
    fn target_spelled_differently_never_replaces_a_source() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        small_case(&a, "rowid:1");
        small_case(&b, "rowid:2");
        let before = crate::file_sha256(&a).expect("hash");
        // The same path, written differently (`Path ==` only normalises `.` and double `/`).
        std::fs::create_dir(dir.path().join("x")).expect("dir");
        let out = dir.path().join("x").join("..").join("a.db");
        let r = merge(&[src("A", &a), src("B", &b)], &out, &mut |_| {});
        assert!(r.is_err(), "destination is one of the sources");
        assert_eq!(crate::file_sha256(&a).expect("hash"), before, "unchanged");
    }

    #[test]
    fn failed_merge_leaves_no_case_file() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        small_case(&a, "rowid:1");
        // Second source: case file missing a table (damaged).
        let b = dir.path().join("b.db");
        small_case(&b, "rowid:2");
        Connection::open(&b)
            .expect("b")
            .execute_batch("DROP TABLE artifact_media;")
            .expect("drop");
        let out = dir.path().join("out").join("case.db");
        let r = merge(&[src("A", &a), src("B", &b)], &out, &mut |_| {});
        assert!(r.is_err());
        assert!(!out.exists(), "no half case file at the destination");
        let left: Vec<_> = std::fs::read_dir(out.parent().expect("dir"))
            .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn merges_and_is_deterministic() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        small_case(&a, "rowid:1");
        small_case(&b, "rowid:2");
        let mut hashes = vec![];
        for name in ["m1.db", "m2.db"] {
            let out = dir.path().join(name);
            let r = merge(&[src("A", &a), src("B", &b)], &out, &mut |_| {}).expect("merge");
            assert_eq!((r.artifacts, r.source_files), (2, 2));
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            assert!(!dir.path().join(format!("{name}.partial")).exists());
            hashes.push(crate::file_sha256(&out).expect("hash"));
        }
        assert_eq!(hashes[0], hashes[1], "byte-identisch");
        let c = crate::open_read_only(&dir.path().join("m1.db")).expect("open");
        let paths: Vec<String> = c
            .prepare("SELECT path FROM source_files ORDER BY id")
            .expect("prep")
            .query_map([], |r| r.get(0))
            .expect("q")
            .collect::<rusqlite::Result<_>>()
            .expect("rows");
        assert_eq!(paths, ["A/data/a.db", "B/data/a.db"]);
    }

    #[test]
    fn superseded_description_of_a_source_stays_in_its_provenance() {
        let dir = tempfile::tempdir().expect("tmp");
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        small_case(&a, "rowid:1");
        small_case(&b, "rowid:2");
        // Source B was processed with version 2 of the description.
        let v2 = YAML.replace("version: 1", "version: 2");
        Connection::open(&b)
            .expect("b")
            .execute(
                "UPDATE descriptions SET version = 2, sha256 = 'def', yaml = ?1",
                [&v2],
            )
            .expect("v2");
        let out = dir.path().join("m.db");
        let r = merge(&[src("A", &a), src("B", &b)], &out, &mut |_| {}).expect("merge");
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        let c = crate::open_read_only(&out).expect("open");
        let (v, sha): (i64, String) = c
            .query_row("SELECT version, sha256 FROM descriptions", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("desc");
        assert_eq!((v, sha.as_str()), (2, "def"));
        let sources: serde_json::Value =
            serde_json::from_str(&crate::meta(&c, "sources").expect("sources")).expect("json");
        // A's records came from version 1: its description stays complete with the source.
        let kept = &sources[0]["descriptions"][0];
        assert_eq!(kept["version"], 1);
        assert_eq!(kept["sha256"], "abc");
        assert_eq!(kept["yaml"], YAML);
        assert!(sources[1].get("descriptions").is_none());
    }

    #[test]
    fn merges_case_files_of_schema_1() {
        // Schema 1: without `sha1`, `description_files`, `record_key`, `perceptual`.
        let dir = tempfile::tempdir().expect("tmp");
        let mut cases = vec![];
        for name in ["a.db", "b.db"] {
            let p = dir.path().join(name);
            let c = Connection::open(&p).expect("old");
            c.execute_batch(crate::MIGRATIONS[0]).expect("schema 1");
            c.execute_batch(
                "INSERT INTO meta VALUES ('schema_version', '1');
                 INSERT INTO descriptions VALUES ('android/com.example.chat/messages', 1, 'abc', 'kein yaml: [');
                 INSERT INTO source_files(id, path, size, sha256, md5) VALUES (1, 'data/a.db', 1, 's', 'm');
                 INSERT INTO artifacts(description_id, source_file_id, source_ref, data) VALUES ('android/com.example.chat/messages', 1, 'rowid:1', '{}');",
            )
            .expect("rows");
            cases.push(p);
        }
        let out = dir.path().join("m.db");
        let r = merge(
            &[src("A", &cases[0]), src("B", &cases[1])],
            &out,
            &mut |_| {},
        )
        .expect("merge");
        assert_eq!(r.artifacts, 2);
        // The unreadable description file is reported, not silently skipped.
        assert!(
            r.warnings.iter().any(|w| w.contains("does not parse")),
            "{:?}",
            r.warnings
        );
    }

    /// Taking over a sidecar (merge, case with exhibits): tags, comments (with and without a
    /// tag) and bookmarks of many records arrive complete and mapped to the new keys.
    #[test]
    fn imports_annotations_in_batches() {
        let dir = tempfile::tempdir().expect("tmp");
        let src_path = dir.path().join("src.notes.db");
        let src = Notes::open_unbound(&src_path).expect("src");
        let red = src.create_tag("Red", "#f00", "a").expect("tag");
        let blue = src.create_tag("Blue", "#00f", "b").expect("tag");
        let n = 50;
        let old: Vec<String> = (0..n).map(|i| format!("r:{:032x}", i)).collect();
        src.set_tag(&old, red.id, true, "a").expect("tags");
        src.set_tag(&old[..10], blue.id, true, "b").expect("tags");
        for t in &old[..5] {
            src.add_note_tagged(t, "with tag", "a", Some(blue.id))
                .expect("note");
        }
        src.add_note(&old[7], "comment", "c").expect("note");
        src.set_bookmark(&old[1], true, "a").expect("bm");
        src.set_bookmark(&old[2], true, "b").expect("bm");
        drop(src);
        let keys: HashMap<String, String> = (0..n)
            .map(|i| (format!("{:032x}", i), format!("{:032x}", i + 1000)))
            .collect();
        let target = Notes::open_unbound(&dir.path().join("t.notes.db")).expect("target");
        let got = target
            .import_annotations(&src_path, &keys, "A1")
            .expect("import");
        let new = |i: usize| format!("r:{:032x}", i + 1000);
        let tags = target.tags().expect("tags");
        let id = |name: &str| tags.iter().find(|t| t.name == name).map(|t| t.id);
        let (red, blue) = (id("Red").expect("red"), id("Blue").expect("blue"));
        let all: Vec<String> = (0..n).map(new).collect();
        let on = target.tags_for(&all).expect("tags_for");
        assert_eq!(on.len(), n);
        assert!(on[&new(0)].contains(&red) && on[&new(0)].contains(&blue));
        assert!(on[&new(20)].contains(&red) && !on[&new(20)].contains(&blue));
        let notes = target.notes(&new(3)).expect("notes");
        assert_eq!(notes.len(), 1);
        assert_eq!(
            (notes[0].text.as_str(), notes[0].tag_id),
            ("with tag", blue)
        );
        assert_eq!(target.notes(&new(7)).expect("notes")[0].text, "comment");
        let mut bm = target.bookmarks().expect("bookmarks");
        bm.sort();
        assert_eq!(bm, [new(1), new(2)]);
        // Tag assignments (incl. the comment and bookmark tags) and the comments themselves.
        assert!(got >= (n + 10 + 5 + 1) as i64, "{got}");
    }

    /// `fall add` imports before it saves `fall.json`; a retry after a failure or kill in
    /// between imports the same sidecar again. Nothing may be doubled, not even the log.
    #[test]
    fn importing_twice_adds_nothing() {
        let dir = tempfile::tempdir().expect("tmp");
        let src_path = dir.path().join("src.notes.db");
        let src = Notes::open_unbound(&src_path).expect("src");
        let red = src.create_tag("Red", "#f00", "a").expect("tag");
        let old: Vec<String> = (0..20).map(|i| format!("r:{:032x}", i)).collect();
        src.set_tag(&old, red.id, true, "a").expect("tags");
        src.add_note_tagged(&old[0], "same text", "a", Some(red.id))
            .expect("note");
        src.add_note(&old[1], "plain", "b").expect("note");
        src.set_bookmark(&old[2], true, "a").expect("bm");
        drop(src);
        let keys: HashMap<String, String> = (0..20)
            .map(|i| (format!("{:032x}", i), format!("{:032x}", i + 500)))
            .collect();
        let target = Notes::open_unbound(&dir.path().join("t.notes.db")).expect("target");
        let count = |sql: &str| -> i64 {
            target
                .conn()
                .query_row(sql, [], |r| r.get(0))
                .expect("count")
        };
        let first = target
            .import_annotations(&src_path, &keys, "A1")
            .expect("import");
        assert!(first > 0);
        let state = |c: &dyn Fn(&str) -> i64| {
            (
                c("SELECT count(*) FROM tags"),
                c("SELECT count(*) FROM tag_links"),
                c("SELECT count(*) FROM notes"),
                c(
                    "SELECT count(*) FROM activity WHERE action IN ('tag.set', 'note.add', 'tag.create')",
                ),
            )
        };
        let before = state(&count);
        assert_eq!(before.2, 2);
        let again = target
            .import_annotations(&src_path, &keys, "A1")
            .expect("import again");
        assert_eq!(again, 0);
        assert_eq!(state(&count), before);
        // The creation time of a comment is taken over, not the time of the import.
        let src = Notes::open_unbound(&src_path).expect("src");
        let orig = src.notes(&old[0]).expect("notes")[0].created_at;
        let new = target.notes(&format!("r:{:032x}", 500)).expect("notes");
        assert_eq!(new[0].created_at, orig);
    }
}
