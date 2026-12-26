//! JSONL: one line per artifact, sorted by artifact ID.
//!
//! ```json
//! {"id":1,"record_key":"3f0c…","description_id":"android/com.example.chat/messages","deleted":false,
//!  "ts":1792504992000000000,"ts_iso":"2026-10-20T14:03:12Z","data":{…},"time_raw":{"timestamp":1792504992000},
//!  "fields":{"id":"string","timestamp":"datetime",…},"timeline":["timestamp"],"error":null,
//!  "provenance":{"path":"data/…/msgstore.db","sha256":"…","md5":"…","source_ref":"rowid:101",
//!                "description_sha256":"…","description_version":1,"description_status":"tested",
//!                "engine_version":"0.1.0","catalog_commit":"…"},
//!  "media":[{"field":"media","sha256":"…","md5":"…","mime":"image/png","size":4341,
//!            "store_path":"1a/1adae6…","source_path":"data/…/IMG-0001.png",
//!            "match_method":"exact","match_candidates":1}]}
//! ```
//!
//! `record_key` is the stable key of the artifact (ADR 0012), `deleted` marks a record recovered
//! from an earlier state of the source (`source_ref` starts with `recovered:`, Q3 of the canonical
//! data layer; the same flag the viewer shows), `time_raw` holds the raw values of
//! the datetime fields before conversion (missing without such values); `match_method`/
//! `match_candidates` tell how a path was matched to a media item (NULL for embedded blobs).
//!
//! `fields` (field types from the description file) and `timeline` (the datetime fields of the
//! timeline, the first is the primary time) make every line interpretable without the case file;
//! the integrations (Autopsy, Plaso) use them to type attributes and events. Both are missing when
//! the embedded description file does not parse.
//!
//! `store_path` is relative to the media store (`case.media/`), `source_path` is the path in the
//! image (if the media item has a source file of its own).

use crate::source::{Artifact, CaseFile, SourceFile};
use crate::{ExportReport, ExportedFile, Format, Result, write_atomic};
use serde_json::{Map, Value, json};
use std::path::Path;

pub fn export_jsonl(case: &Path, out: &Path) -> Result<ExportReport> {
    let cf = CaseFile::open(case)?;
    let mut rows = 0u64;
    let sha256 = write_atomic(out, |w| {
        cf.for_each_artifact(None, |a| {
            let line = serde_json::to_string(&artifact_json(&cf, &a))?;
            w.write_all(line.as_bytes())?;
            w.write_all(b"\n")?;
            rows += 1;
            Ok(())
        })
    })?;
    Ok(ExportReport {
        format: Format::Jsonl,
        case_sha256: cf.case_sha256.clone(),
        manifest: None,
        out: out.to_path_buf(),
        artifacts: rows,
        files: vec![ExportedFile {
            path: out.to_path_buf(),
            sha256,
            rows,
        }],
        warnings: cf.problems(),
        annotations: None,
    })
}

/// The JSON object of a JSONL line (also used by the Parquet export for `provenance`/`media`).
pub fn artifact_json(cf: &CaseFile, a: &Artifact) -> Value {
    let data = match serde_json::from_str::<Value>(&a.data) {
        Ok(v) => v,
        Err(_) => Value::String(a.data.clone()),
    };
    let mut o = Map::new();
    o.insert("id".into(), json!(a.id));
    o.insert("record_key".into(), json!(a.record_key));
    o.insert("description_id".into(), json!(a.description_id));
    o.insert(
        "deleted".into(),
        json!(flown6_case::is_deleted(&a.source_ref)),
    );
    o.insert("ts".into(), json!(a.ts));
    o.insert("ts_iso".into(), json!(a.ts.map(crate::time::format_iso)));
    o.insert("data".into(), data);
    if let Some(raw) = a
        .time_raw
        .as_deref()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
    {
        o.insert("time_raw".into(), raw);
    }
    if let Some(d) = cf
        .descriptions
        .get(&a.description_id)
        .and_then(|i| i.parsed.as_ref())
    {
        let fields: Map<String, Value> = d
            .fields
            .iter()
            .map(|(k, f)| (k.clone(), json!(f.ty.as_str())))
            .collect();
        o.insert("fields".into(), Value::Object(fields));
        o.insert("timeline".into(), json!(d.timeline_fields()));
    }
    o.insert("error".into(), json!(a.error));
    o.insert("provenance".into(), provenance_json(cf, a));
    o.insert("media".into(), Value::Array(media_json(cf, a)));
    Value::Object(o)
}

pub fn provenance_json(cf: &CaseFile, a: &Artifact) -> Value {
    let sf = cf.source_file(a.source_file_id);
    let sf = sf.as_ref();
    let d = cf.descriptions.get(&a.description_id);
    let mut p = json!({
        "path": sf.map(|s| s.path.as_str()),
        "sha256": sf.map(|s| s.sha256.as_str()),
        "md5": sf.map(|s| s.md5.as_str()).filter(|s| !s.is_empty()),
        "sha1": sf.and_then(|s| s.sha1.as_deref()),
        "source_ref": a.source_ref,
        "description_sha256": d.map(|d| d.sha256.as_str()),
        "description_version": d.map(|d| d.version),
        "description_status": d.map(|d| d.status()),
        "engine_version": cf.meta("engine_version"),
        "catalog_commit": cf.meta("catalog_commit"),
    });
    // The path is a placeholder: the entry of the source file is lost (ADR 0065).
    if sf.is_some_and(SourceFile::is_unknown) {
        p["source_file_unknown"] = json!(true);
    }
    p
}

pub fn media_json(cf: &CaseFile, a: &Artifact) -> Vec<Value> {
    a.media
        .iter()
        .map(|m| {
            json!({
                "field": m.field,
                "sha256": m.sha256,
                "md5": Some(m.md5.as_str()).filter(|s| !s.is_empty()),
                "sha1": m.sha1,
                "mime": m.mime,
                "size": m.size,
                "store_path": m.store_path(),
                "source_path": m.source_file_id.and_then(|id| cf.source_file(id)).map(|s| s.path),
                "match_method": m.match_method,
                "match_candidates": m.match_candidates,
            })
        })
        .collect()
}
