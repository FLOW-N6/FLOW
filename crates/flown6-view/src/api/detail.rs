//! Detail of one record (with raw source on request).

use super::*;

/// Raw source of a record in the detail.
#[derive(Clone, Copy)]
pub enum Raw {
    No,
    /// Detail click: deferred (`{deferred: true}`) whenever an image is behind the case; the
    /// source tab fetches it with `/api/artifacts/{id}/raw`.
    IfOpen,
    Always,
}

pub fn artifact_detail_json(c: &Connection, st: &AppState, id: i64, raw: Raw) -> ApiResult<J> {
    let mut row = c.query_row(
        &format!("SELECT {ARTIFACT_COLS} FROM {FROM} WHERE a.id = ?1"),
        [id],
        |r| artifact_json(r, 0),
    )?;
    fill_media(c, st, std::slice::from_mut(&mut row))?;
    // Schema 11 (ADR 0088): raw values and WAL origin of the record, local file-system times.
    let schema11 = flown6_case::has_column(c, "artifacts", "raw_values");
    if schema11 {
        let (raw, origin) = c.query_row(
            "SELECT raw_values, origin FROM artifacts WHERE id = ?1",
            [id],
            |r| Ok((text_lossy(r, 0), text_lossy(r, 1))),
        )?;
        if let Some(raw) = raw.and_then(|t| serde_json::from_str::<J>(&t).ok()) {
            row["rawValues"] = raw;
        }
        if let Some(o) = origin {
            row["origin"] = J::String(o);
        }
    }
    let sf_id = row["sourceFileId"].as_i64().unwrap_or(0);
    let local = if flown6_case::has_column(c, "source_files", "local_times") {
        "local_times"
    } else {
        "NULL"
    };
    // Schema 12: milliseconds, `$FILE_NAME` times, hash notes.
    let v12 = if flown6_case::has_column(c, "source_files", "hash_note") {
        "mtime_ms, ctime_ms, atime_ms, btime_ms, fn_mtime, fn_ctime, fn_atime, fn_btime, hash_note, hashed_bytes"
    } else {
        "NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL"
    };
    let source_file = c.query_row(
        &format!(
            "SELECT id, path, size, sha256, md5, mtime, ctime, atime, btime, inode, {local}, {v12} FROM source_files WHERE id = ?1"
        ),
        [sf_id],
        |r| {
            Ok(SourceFileInfo {
                id: int_lossy(r, 0),
                path: text_lossy(r, 1).unwrap_or_default(),
                size: int_lossy(r, 2),
                sha256: text_lossy(r, 3).unwrap_or_default(),
                md5: text_lossy(r, 4).unwrap_or_default(),
                mtime: opt_int_lossy(r, 5),
                ctime: opt_int_lossy(r, 6),
                atime: opt_int_lossy(r, 7),
                btime: opt_int_lossy(r, 8),
                inode: text_lossy(r, 9),
                local_times: text_lossy(r, 10)
                    .map(|t| {
                        t.split(',')
                            .filter(|x| !x.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                mtime_ms: opt_int_lossy(r, 11),
                ctime_ms: opt_int_lossy(r, 12),
                atime_ms: opt_int_lossy(r, 13),
                btime_ms: opt_int_lossy(r, 14),
                fn_mtime: opt_int_lossy(r, 15),
                fn_ctime: opt_int_lossy(r, 16),
                fn_atime: opt_int_lossy(r, 17),
                fn_btime: opt_int_lossy(r, 18),
                hash_note: text_lossy(r, 19).filter(|t| !t.is_empty()),
                hashed_bytes: opt_int_lossy(r, 20),
            })
        },
    )?;
    let did = row["descriptionId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let desc = st.catalog.get(&did);
    row["sourceFile"] = serde_json::to_value(source_file).unwrap_or(J::Null);
    row["listHits"] =
        crate::lists_api::record_hits_json(c, row["recordKey"].as_str().unwrap_or_default())?;
    let description = match desc {
        Some(d) => DescriptionRef {
            id: d.id.clone(),
            version: Some(d.version),
            sha256: Some(d.sha256.clone()),
            title: Some(d.title()),
            status: Some(d.status().to_string()),
            seed: Some(d.is_seed()),
            local: Some(
                d.local
                    .then(|| crate::contrib_rounds::local_status(&st.config_dir, &d.id, &d.sha256)),
            ),
            excerpt: Some(catalog::excerpt(&d.yaml)),
            missing: None,
        },
        None => DescriptionRef {
            id: did,
            missing: Some(true),
            ..Default::default()
        },
    };
    row["description"] = serde_json::to_value(description).unwrap_or(J::Null);
    row["extraction"] =
        extraction_json(c, row["descriptionId"].as_str().unwrap_or_default(), sf_id)?;
    // The raw source re-reads the source file from the image (a database out of a zip: about
    // half a second per click on a real phone image; in a fall the exhibit's image may first
    // have to be opened, seconds to minutes). Not on every click: the source tab fetches it
    // separately (`/api/artifacts/{id}/raw`). In a fall the image starts opening in the
    // background now, so that it is usually ready by then.
    let deferred = matches!(raw, Raw::IfOpen) && st.image.is_some();
    if flown6_case::is_unknown_source(
        row["path"].as_str().unwrap_or_default(),
        row["sourceSha256"].as_str().unwrap_or_default(),
    ) {
        // Nothing to read in the image: which file it was is lost (ADR 0065).
        if !matches!(raw, Raw::No) {
            row["raw"] = json!({
                "available": false,
                "reason": "The source file is unknown: its entry was lost through damage to the case file.",
            });
        }
    } else if deferred {
        if let Some(p) = st.image.as_deref().and_then(|i| i.prefixed()) {
            let path = row["path"].as_str().unwrap_or_default();
            if !p.is_ready(path) {
                p.prepare_in_background(path);
            }
        }
        row["raw"] = json!({ "available": false, "deferred": true });
    } else if !matches!(raw, Raw::No) {
        let path = row["path"].as_str().unwrap_or_default().to_string();
        let source_ref = row["sourceRef"].as_str().unwrap_or_default().to_string();
        // Local description (ADR 0060): `.ksy` from its staging folder.
        let local_root = desc
            .filter(|d| d.local)
            .and_then(|d| crate::contrib_rounds::local_root(&st.config_dir, &d.id));
        row["raw"] = hooks::raw_source(
            st.image.as_deref(),
            local_root.as_deref().or(st.catalog_root.as_deref()),
            desc.and_then(|d| d.parsed.as_ref().map(|p| (p, d.sha256.as_str()))),
            &path,
            &source_ref,
            &st.raw_cache,
        );
    }
    Ok(row)
}

/// How the record's file was read by its description (`description_files`, ADR 0088): variant,
/// uncovered structure, the error that ended the reading (records up to then exist) and notes on
/// limits. Null if the case file records nothing for the file (the usual case) or predates
/// schema 3.
fn extraction_json(c: &Connection, description_id: &str, source_file_id: i64) -> ApiResult<J> {
    let has_table = c
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'description_files'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !has_table {
        return Ok(J::Null);
    }
    let row = c
        .query_row(
            "SELECT variant, uncovered, detail FROM description_files WHERE description_id = ?1 AND source_file_id = ?2",
            rusqlite::params![description_id, source_file_id],
            |r| Ok((text_lossy(r, 0), int_lossy(r, 1) != 0, text_lossy(r, 2))),
        )
        .optional()?;
    let Some((variant, uncovered, detail)) = row else {
        return Ok(J::Null);
    };
    let detail: J = detail
        .and_then(|d| serde_json::from_str(&d).ok())
        .unwrap_or(J::Null);
    let e = Extraction {
        variant,
        uncovered,
        error: detail["error"].as_str().map(str::to_string),
        notes: detail["notes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|n| n.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    };
    Ok(serde_json::to_value(e).unwrap_or(J::Null))
}

pub(crate) async fn artifact_detail(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| {
        let r = s.artifact(id)?;
        s.viewed(&actor, crate::audit::RECORD, &format!("a:{id}"));
        Ok(Json(r))
    })
    .await
}

/// Raw source of a record (opens the exhibit's image in a fall if needed).
pub(crate) async fn artifact_raw(
    State(st): State<StoreRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| {
        let r = s.artifact_raw(id)?;
        s.viewed(&actor, crate::audit::RAW, &format!("a:{id}"));
        Ok(Json(r))
    })
    .await
}
