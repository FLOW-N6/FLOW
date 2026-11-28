//! `flowN6 extract`: copy media byte-identically to `<store>/<aa>/<sha256>`.
//! The source is the image; embedded media (blobs in a DB) are re-read via their row.
//! Every copy is re-hashed before renaming.

use flown6_image::ImageSource;
use rusqlite::Connection;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Default, serde::Serialize)]
pub struct ExtractSummary {
    pub store: String,
    pub copied: u64,
    pub already_present: u64,
    pub skipped_too_large: u64,
    /// Left out because in [`ExtractOptions::skip`] (e.g. blocked files).
    pub skipped_blocked: u64,
    pub missing: u64,
    pub bytes: u64,
}

/// Options for [`extract_media_with`].
#[derive(Default)]
pub struct ExtractOptions<'a> {
    /// Largest file that is copied; `u64::MAX` = no limit.
    pub max_size: u64,
    /// Catalog for embedded media (blob in a DB).
    pub catalog_root: Option<&'a Path>,
    /// Media (SHA-256) that are not copied.
    pub skip: Option<&'a HashSet<String>>,
    /// Cancellation from outside; the function then ends with an error.
    pub cancel: Option<&'a AtomicBool>,
}

/// Message of [`extract_media_with`] after a cancellation via [`ExtractOptions::cancel`].
pub const CANCELLED: &str = "Cancelled";

struct MediaRow {
    sha: String,
    size: i64,
    path: Option<String>,
    file_sha: Option<String>,
    offset: Option<i64>,
    length: Option<i64>,
    artifact: Option<i64>,
    field: Option<String>,
}

pub fn extract_media(
    case: &Path,
    image: &dyn ImageSource,
    store: &Path,
    max_size: u64,
    catalog_root: Option<&Path>,
    progress: &mut dyn FnMut(&str),
) -> Result<ExtractSummary, String> {
    let opts = ExtractOptions {
        max_size,
        catalog_root,
        ..Default::default()
    };
    extract_media_with(case, image, store, &opts, progress)
}

/// Like [`extract_media`], with block list and cancellation. Files and carved areas are
/// streamed (even several GB need no working memory), embedded blobs are read in memory.
pub fn extract_media_with(
    case: &Path,
    image: &dyn ImageSource,
    store: &Path,
    opts: &ExtractOptions,
    progress: &mut dyn FnMut(&str),
) -> Result<ExtractSummary, String> {
    let conn = flown6_case::open_read_only(case).map_err(|e| e.to_string())?;
    // Older case files do not know `media.offset`/`length` (carved media) yet.
    let carved = conn
        .prepare("SELECT offset, length FROM media LIMIT 0")
        .is_ok();
    let range = if carved {
        "m.offset, m.length"
    } else {
        "NULL, NULL"
    };
    let rows: Vec<MediaRow> = {
        let mut st = conn
            .prepare(&format!(
                "SELECT m.sha256, m.size, f.path, f.sha256, {range},
                        (SELECT am.artifact_id FROM artifact_media am WHERE am.media_sha256 = m.sha256 ORDER BY am.artifact_id LIMIT 1),
                        (SELECT am.field FROM artifact_media am WHERE am.media_sha256 = m.sha256 ORDER BY am.artifact_id LIMIT 1)
                 FROM media m LEFT JOIN source_files f ON f.id = m.source_file_id ORDER BY m.sha256"
            ))
            .map_err(|e| e.to_string())?;
        let it = st
            .query_map([], |r| {
                Ok(MediaRow {
                    sha: r.get(0)?,
                    size: r.get(1)?,
                    path: r.get(2)?,
                    file_sha: r.get(3)?,
                    offset: r.get(4)?,
                    length: r.get(5)?,
                    artifact: r.get(6)?,
                    field: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        it.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    let mut s = ExtractSummary {
        store: store.display().to_string(),
        ..Default::default()
    };
    let total = rows.len();
    let mut last = std::time::Instant::now();
    for (i, m) in rows.into_iter().enumerate() {
        if opts.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(CANCELLED.into());
        }
        if last.elapsed().as_secs() >= 5 {
            last = std::time::Instant::now();
            progress(&format!(
                "Media: {i} of {total} checked, {} copied",
                s.copied
            ));
        }
        let sha = &m.sha;
        let Some(target) = flown6_case::store::media_path(store, sha) else {
            continue;
        };
        if opts.skip.is_some_and(|b| b.contains(sha)) {
            s.skipped_blocked += 1;
            continue;
        }
        if target.is_file() {
            s.already_present += 1;
            continue;
        }
        if u64::try_from(m.size).unwrap_or(u64::MAX) > opts.max_size {
            s.skipped_too_large += 1;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // Every copy is an activity with a budget (ADR 0065): an embedded blob is re-read via
        // the extractor and can hang on damaged data or crash.
        let key = format!("media:{sha}");
        if flown6_guard::skipped(&key).is_some() {
            s.missing += 1;
            progress(&format!("skipped (crash in an earlier attempt): {sha}"));
            continue;
        }
        let act = flown6_guard::enter(
            &key,
            flown6_guard::Budget::for_bytes(u64::try_from(m.size).unwrap_or(0)),
        );
        let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<Option<u64>, String> {
                Ok(match (&m.path, &m.file_sha, m.offset, m.length) {
                    // Carved: area of the source file.
                    (Some(p), _, Some(o), Some(l)) if o >= 0 && l >= 0 => match image.open(p) {
                        Ok(mut f) => {
                            if f.seek(SeekFrom::Start(o as u64)).is_ok() {
                                let mut g = flown6_guard::GuardedRead(f.take(l as u64));
                                write_verified(&mut g, &target, sha, opts.cancel)?
                            } else {
                                None
                            }
                        }
                        Err(_) => None,
                    },
                    // A file of its own in the image.
                    (Some(p), Some(fs), _, _) if fs == sha => match image.open(p) {
                        Ok(f) => write_verified(
                            &mut flown6_guard::GuardedRead(f),
                            &target,
                            sha,
                            opts.cancel,
                        )?,
                        Err(_) => None,
                    },
                    // Embedded: re-read the blob via the row.
                    (Some(p), _, _, _) => match (opts.catalog_root, m.artifact, &m.field) {
                        (Some(root), Some(aid), Some(field)) => {
                            match embedded_blob(&conn, image, root, p, aid, field) {
                                Some(data) => {
                                    write_verified(&mut data.as_slice(), &target, sha, opts.cancel)?
                                }
                                None => None,
                            }
                        }
                        _ => None,
                    },
                    _ => None,
                })
            },
        ));
        drop(act);
        let written = match attempt {
            Ok(r) => r?,
            Err(_) => None,
        };
        match written {
            Some(n) => {
                s.copied += 1;
                s.bytes += n;
            }
            None => {
                s.missing += 1;
                progress(&format!("not found or hash differs: {sha}"));
            }
        }
    }
    Ok(s)
}

/// Writes `data` to `target` (via `<target>.partial`) and hashes it along the way. If the SHA-256
/// does not match `sha` or the source cannot be read, nothing is left behind (`None`).
/// Errors while writing (e.g. disk full) and a cancellation are errors.
pub fn write_verified(
    data: &mut dyn Read,
    target: &Path,
    sha: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Option<u64>, String> {
    use sha2::{Digest, Sha256};
    let tmp = target.with_extension("partial");
    let mut out = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    let fail = |e: String| {
        let _ = std::fs::remove_file(&tmp);
        e
    };
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(fail(CANCELLED.into()));
        }
        let got = match data.read(&mut buf) {
            Ok(0) => break,
            Ok(g) => g,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // Source not readable: like "not found".
            Err(_) => {
                drop(out);
                let _ = std::fs::remove_file(&tmp);
                return Ok(None);
            }
        };
        hasher.update(&buf[..got]);
        out.write_all(&buf[..got])
            .map_err(|e| fail(format!("{}: {e}", tmp.display())))?;
        n += got as u64;
    }
    if flown6_catalog::hex(&hasher.finalize()) != sha {
        drop(out);
        let _ = std::fs::remove_file(&tmp);
        return Ok(None);
    }
    out.sync_all()
        .map_err(|e| fail(format!("{}: {e}", tmp.display())))?;
    drop(out);
    std::fs::rename(&tmp, target).map_err(|e| fail(format!("{}: {e}", target.display())))?;
    Ok(Some(n))
}

fn embedded_blob(
    conn: &Connection,
    image: &dyn ImageSource,
    root: &Path,
    path: &str,
    artifact: i64,
    field: &str,
) -> Option<Vec<u8>> {
    let (source_ref, yaml): (String, String) = conn
        .query_row(
            "SELECT a.source_ref, d.yaml FROM artifacts a JOIN descriptions d ON d.id = a.description_id WHERE a.id = ?1",
            [artifact],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    embedded_from_row(image, root, path, &source_ref, &yaml, field)
}

/// Location of an embedded media item (blob in a row, also decrypted attachments):
/// path of the source file, `source_ref` and description file of the first row, field. `None` for
/// media that are a file of their own in the image (`media.sha256` = SHA-256 of the source file) or
/// were carved (`offset`/`length`).
pub fn embedded_location(
    conn: &Connection,
    sha256: &str,
) -> Option<(String, String, String, String)> {
    conn.query_row(
        "SELECT f.path, a.source_ref, d.yaml, am.field FROM media m
           JOIN source_files f ON f.id = m.source_file_id
           JOIN artifact_media am ON am.media_sha256 = m.sha256
           JOIN artifacts a ON a.id = am.artifact_id
           JOIN descriptions d ON d.id = a.description_id
          WHERE m.sha256 = ?1 AND m.offset IS NULL AND f.sha256 <> m.sha256
          ORDER BY am.artifact_id LIMIT 1",
        [sha256],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .ok()
}

/// Re-read an embedded media item via its row (like `flowN6 extract`); the caller checks the hash.
pub fn embedded_from_row(
    image: &dyn ImageSource,
    root: &Path,
    path: &str,
    source_ref: &str,
    yaml: &str,
    field: &str,
) -> Option<Vec<u8>> {
    let desc = flown6_catalog::parse_yaml(yaml).ok()?;
    let row = crate::raw::source_row(image, root, &desc, path, source_ref).ok()??;
    let f = desc.fields.get(field)?;
    match crate::value::lookup(&row.node, row.key.as_deref(), row.index, &f.from)? {
        crate::value::Value::Bytes(b) => Some(b),
        crate::value::Value::Proto(crate::proto::Proto::Len { bytes, .. }) => Some(bytes),
        _ => None,
    }
}
