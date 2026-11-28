//! Parquet export. Layout of `--out <dir>`:
//!
//! ```text
//! <dir>/artifacts.parquet          all artifacts, `data` as a JSON string
//! <dir>/<view_name>.parquet        per description file with at least one record, `data` as a
//!                                  struct with typed fields
//!                                  (e.g. android.com_example_chat.messages.parquet)
//! ```
//!
//! Common columns, sorted by artifact ID: `id` (int64), `description_id` (string),
//! `ts` (timestamp[ns, UTC]), `ts_iso` (string), `data`, `error` (string),
//! `provenance` (struct: path, sha256, md5, source_ref, description_sha256, description_version,
//! description_status, engine_version, catalog_commit), `media` (list<struct: field, sha256, md5,
//! mime, size, store_path, source_path>), `record_key` (string, stable key, ADR 0012),
//! `time_raw` (string, JSON {field: raw value} of the datetime fields, NULL without such values),
//! `deleted` (bool, record recovered from an earlier state of the source: `source_ref` starts with
//! `recovered:`, Q3 of the canonical data layer).
//!
//! Types in the `data` struct from the field types of the description file: string → string,
//! integer → int64, float → float64, boolean → bool, datetime → timestamp[ns, UTC],
//! blob → struct{len: int64, sha256: string}, media_ref → string (path; for embedded bytes the
//! JSON `{len, sha256}`), json → string (JSON text). integer/boolean are converted as in the CASE
//! export (number as text, integral f64, 0/1). Values that do not fit the type (conversion errors
//! in the case file) are NULL; the error is in `error`.
//!
//! A description file without records gets no file (a run embeds the whole catalog; most
//! descriptions find nothing). `artifacts.parquet` is always written, also when empty.
//!
//! A description file whose embedded copy does not parse gets no file of its own (warning in the
//! report); its artifacts are in `artifacts.parquet`.

use crate::source::{Artifact, CaseFile, DescriptionInfo, SourceFile};
use crate::{ExportError, ExportReport, ExportedFile, Format, Result, write_atomic_with};
use arrow::array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, ListArray, RecordBatch, StringArray,
    StructArray, TimestampNanosecondArray,
};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::datatypes::{DataType, Field, Fields, Schema, TimeUnit};
use flown6_catalog::{Description, FieldType};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

const BATCH: usize = 8192;

pub fn export_parquet(case: &Path, out_dir: &Path) -> Result<ExportReport> {
    if out_dir.is_file() {
        return Err(ExportError::Output(format!(
            "{} is a file; Parquet needs a directory",
            out_dir.display()
        )));
    }
    std::fs::create_dir_all(out_dir)?;
    let cf = CaseFile::open(case)?;
    let mut files = Vec::new();
    let mut warnings = Vec::new();

    let all = out_dir.join("artifacts.parquet");
    let (sha, rows) = write_table(&cf, &all, None, None)?;
    files.push(ExportedFile {
        path: all,
        sha256: sha,
        rows,
    });

    let mut used = BTreeSet::new();
    used.insert("artifacts".to_string());
    for info in cf.descriptions.values() {
        let Some(d) = &info.parsed else {
            warnings.push(format!(
                "{}: embedded description file does not parse – only in artifacts.parquet",
                info.id
            ));
            continue;
        };
        // Without records no file: a run embeds every description of the catalog, most of
        // them find nothing (hundreds of empty files otherwise).
        if !cf.has_artifacts(&info.id)? {
            continue;
        }
        let mut name = file_stem(&d.view_name());
        let mut n = 2;
        while !used.insert(name.clone()) {
            name = format!("{}-{n}", file_stem(&d.view_name()));
            n += 1;
        }
        let path = out_dir.join(format!("{name}.parquet"));
        let (sha, rows) = write_table(&cf, &path, Some(info), Some(d))?;
        files.push(ExportedFile {
            path,
            sha256: sha,
            rows,
        });
    }
    // `--overwrite` into a directory of an earlier export: files this export did not write
    // (e.g. a description without records now) would pass for part of it. They are left alone
    // but named; `SHA256SUMS.txt` lists only the files of this export.
    let written: BTreeSet<&Path> = files.iter().map(|f| f.path.as_path()).collect();
    let mut stale: Vec<String> = std::fs::read_dir(out_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "parquet") && !written.contains(p.as_path()))
        .map(|p| p.display().to_string())
        .collect();
    stale.sort();
    for p in stale {
        warnings.push(format!(
            "{p} is not part of this export (left over from an earlier one) and not in SHA256SUMS.txt"
        ));
    }
    warnings.extend(cf.problems());
    Ok(ExportReport {
        format: Format::Parquet,
        case_sha256: cf.case_sha256.clone(),
        manifest: None,
        out: out_dir.to_path_buf(),
        // Damaged case file: the exported rows instead of the count.
        artifacts: cf.artifact_count().unwrap_or(rows),
        files,
        warnings,
        annotations: None,
    })
}

fn file_stem(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn ts_type() -> DataType {
    DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()))
}

fn provenance_fields() -> Fields {
    Fields::from(vec![
        Field::new("path", DataType::Utf8, true),
        Field::new("sha256", DataType::Utf8, true),
        Field::new("md5", DataType::Utf8, true),
        Field::new("source_ref", DataType::Utf8, false),
        Field::new("description_sha256", DataType::Utf8, true),
        Field::new("description_version", DataType::Int64, true),
        Field::new("description_status", DataType::Utf8, true),
        Field::new("engine_version", DataType::Utf8, true),
        Field::new("catalog_commit", DataType::Utf8, true),
    ])
}

fn media_fields() -> Fields {
    Fields::from(vec![
        Field::new("field", DataType::Utf8, false),
        Field::new("sha256", DataType::Utf8, false),
        Field::new("md5", DataType::Utf8, true),
        Field::new("mime", DataType::Utf8, true),
        Field::new("size", DataType::Int64, false),
        Field::new("store_path", DataType::Utf8, false),
        Field::new("source_path", DataType::Utf8, true),
    ])
}

fn blob_fields() -> Fields {
    Fields::from(vec![
        Field::new("len", DataType::Int64, true),
        Field::new("sha256", DataType::Utf8, true),
    ])
}

fn field_type(t: FieldType) -> DataType {
    match t {
        FieldType::String | FieldType::MediaRef | FieldType::Json => DataType::Utf8,
        FieldType::Integer => DataType::Int64,
        FieldType::Float => DataType::Float64,
        FieldType::Boolean => DataType::Boolean,
        FieldType::Datetime => ts_type(),
        FieldType::Blob => DataType::Struct(blob_fields()),
    }
}

fn data_fields(d: &Description) -> Fields {
    Fields::from(
        d.fields
            .iter()
            .map(|(name, f)| Field::new(name, field_type(f.ty), true))
            .collect::<Vec<_>>(),
    )
}

fn schema(d: Option<&Description>) -> Schema {
    let data_type = match d {
        Some(d) => DataType::Struct(data_fields(d)),
        None => DataType::Utf8,
    };
    let fields = vec![
        Field::new("id", DataType::Int64, false),
        Field::new("description_id", DataType::Utf8, false),
        Field::new("ts", ts_type(), true),
        Field::new("ts_iso", DataType::Utf8, true),
        Field::new("data", data_type, false),
        Field::new("error", DataType::Utf8, true),
        Field::new("provenance", DataType::Struct(provenance_fields()), false),
        Field::new(
            "media",
            DataType::List(Arc::new(Field::new(
                "item",
                DataType::Struct(media_fields()),
                false,
            ))),
            false,
        ),
        Field::new("record_key", DataType::Utf8, false),
        Field::new("time_raw", DataType::Utf8, true),
        Field::new("deleted", DataType::Boolean, false),
    ];
    Schema::new(fields)
}

/// File metadata (Parquet key/value, ordered; the Arrow schema metadata would be a HashMap and
/// thus not byte-stable).
fn key_values(cf: &CaseFile, info: Option<&DescriptionInfo>) -> Vec<KeyValue> {
    let mut kv = vec![KeyValue::new(
        "flown6.export".to_string(),
        "parquet/1".to_string(),
    )];
    for k in [
        "engine_version",
        "catalog_commit",
        "schema_version",
        "created_at",
    ] {
        if let Some(v) = cf.meta(k) {
            kv.push(KeyValue::new(format!("flown6.{k}"), v.to_string()));
        }
    }
    kv.push(KeyValue::new(
        "flown6.case_sha256".to_string(),
        cf.case_sha256.clone(),
    ));
    if let Some(info) = info {
        kv.push(KeyValue::new(
            "flown6.description_id".to_string(),
            info.id.clone(),
        ));
        kv.push(KeyValue::new(
            "flown6.description_sha256".to_string(),
            info.sha256.clone(),
        ));
        kv.push(KeyValue::new(
            "flown6.description_version".to_string(),
            info.version.to_string(),
        ));
    }
    kv
}

fn write_table(
    cf: &CaseFile,
    path: &Path,
    info: Option<&DescriptionInfo>,
    d: Option<&Description>,
) -> Result<(String, u64)> {
    let schema = Arc::new(schema(d));
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_max_row_group_row_count(Some(BATCH * 16))
        .set_key_value_metadata(Some(key_values(cf, info)))
        .build();
    let mut rows = 0u64;
    // `fsync` only for `artifacts.parquet`: one per description file costs seconds for
    // hundreds of mostly small files.
    let sha = write_atomic_with(path, info.is_none(), |w| {
        let mut writer = ArrowWriter::try_new(w, schema.clone(), Some(props))?;
        let mut batch: Vec<Artifact> = Vec::with_capacity(BATCH);
        cf.for_each_artifact(info.map(|i| i.id.as_str()), |a| {
            batch.push(a);
            rows += 1;
            if batch.len() >= BATCH {
                writer.write(&record_batch(cf, &schema, &batch, d)?)?;
                batch.clear();
            }
            Ok(())
        })?;
        if !batch.is_empty() {
            writer.write(&record_batch(cf, &schema, &batch, d)?)?;
        }
        writer.close()?;
        Ok(())
    })?;
    Ok((sha, rows))
}

fn record_batch(
    cf: &CaseFile,
    schema: &Arc<Schema>,
    rows: &[Artifact],
    d: Option<&Description>,
) -> Result<RecordBatch> {
    let id: ArrayRef = Arc::new(Int64Array::from(
        rows.iter().map(|a| a.id).collect::<Vec<_>>(),
    ));
    let desc: ArrayRef = Arc::new(StringArray::from(
        rows.iter()
            .map(|a| a.description_id.as_str())
            .collect::<Vec<_>>(),
    ));
    let ts: ArrayRef = Arc::new(
        TimestampNanosecondArray::from(rows.iter().map(|a| a.ts).collect::<Vec<_>>())
            .with_timezone("UTC"),
    );
    let ts_iso: ArrayRef = Arc::new(StringArray::from(
        rows.iter()
            .map(|a| a.ts.map(crate::time::format_iso))
            .collect::<Vec<_>>(),
    ));
    let data: ArrayRef = match d {
        Some(d) => Arc::new(data_struct(d, rows)?),
        None => Arc::new(StringArray::from(
            rows.iter().map(|a| a.data.as_str()).collect::<Vec<_>>(),
        )),
    };
    let error: ArrayRef = Arc::new(StringArray::from(
        rows.iter().map(|a| a.error.as_deref()).collect::<Vec<_>>(),
    ));
    let provenance: ArrayRef = Arc::new(provenance_struct(cf, rows)?);
    let media: ArrayRef = Arc::new(media_list(cf, rows)?);
    let record_key: ArrayRef = Arc::new(StringArray::from(
        rows.iter()
            .map(|a| a.record_key.as_str())
            .collect::<Vec<_>>(),
    ));
    let time_raw = opt_str_col(rows.iter().map(|a| a.time_raw.as_deref()));
    let deleted: ArrayRef = Arc::new(BooleanArray::from(
        rows.iter()
            .map(|a| flown6_case::is_deleted(&a.source_ref))
            .collect::<Vec<_>>(),
    ));
    Ok(RecordBatch::try_new(
        schema.clone(),
        vec![
            id, desc, ts, ts_iso, data, error, provenance, media, record_key, time_raw, deleted,
        ],
    )?)
}

fn opt_str_col<'a>(it: impl Iterator<Item = Option<&'a str>>) -> ArrayRef {
    Arc::new(StringArray::from(it.collect::<Vec<_>>()))
}

fn provenance_struct(cf: &CaseFile, rows: &[Artifact]) -> Result<StructArray> {
    let sfs: Vec<Option<SourceFile>> = rows
        .iter()
        .map(|a| cf.source_file(a.source_file_id))
        .collect();
    let di = |a: &Artifact| cf.descriptions.get(&a.description_id);
    let cols: Vec<ArrayRef> = vec![
        opt_str_col(sfs.iter().map(|s| s.as_ref().map(|s| s.path.as_str()))),
        opt_str_col(sfs.iter().map(|s| s.as_ref().map(|s| s.sha256.as_str()))),
        opt_str_col(
            sfs.iter()
                .map(|s| s.as_ref().map(|s| s.md5.as_str()).filter(|s| !s.is_empty())),
        ),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|a| a.source_ref.as_str())
                .collect::<Vec<_>>(),
        )),
        opt_str_col(rows.iter().map(|a| di(a).map(|d| d.sha256.as_str()))),
        Arc::new(Int64Array::from(
            rows.iter()
                .map(|a| di(a).map(|d| d.version))
                .collect::<Vec<_>>(),
        )),
        opt_str_col(rows.iter().map(|a| di(a).map(|d| d.status()))),
        opt_str_col(rows.iter().map(|_| cf.meta("engine_version"))),
        opt_str_col(rows.iter().map(|_| cf.meta("catalog_commit"))),
    ];
    Ok(StructArray::try_new(provenance_fields(), cols, None)?)
}

fn media_list(cf: &CaseFile, rows: &[Artifact]) -> Result<ListArray> {
    let items: Vec<&crate::source::MediaLink> = rows.iter().flat_map(|a| a.media.iter()).collect();
    let store: Vec<String> = items.iter().map(|m| m.store_path()).collect();
    let source_paths: Vec<Option<String>> = items
        .iter()
        .map(|m| {
            m.source_file_id
                .and_then(|id| cf.source_file(id))
                .map(|s| s.path)
        })
        .collect();
    let cols: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(
            items.iter().map(|m| m.field.as_str()).collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            items.iter().map(|m| m.sha256.as_str()).collect::<Vec<_>>(),
        )),
        // md5 may be missing (empty in the case file) → null instead of "".
        opt_str_col(
            items
                .iter()
                .map(|m| Some(m.md5.as_str()).filter(|s| !s.is_empty())),
        ),
        opt_str_col(items.iter().map(|m| m.mime.as_deref())),
        Arc::new(Int64Array::from(
            items.iter().map(|m| m.size).collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            store.iter().map(String::as_str).collect::<Vec<_>>(),
        )),
        opt_str_col(source_paths.iter().map(Option::as_deref)),
    ];
    let values = StructArray::try_new(media_fields(), cols, None)?;
    let offsets = OffsetBuffer::<i32>::from_lengths(rows.iter().map(|a| a.media.len()));
    let item = Arc::new(Field::new("item", DataType::Struct(media_fields()), false));
    Ok(ListArray::try_new(item, offsets, Arc::new(values), None)?)
}

fn data_struct(d: &Description, rows: &[Artifact]) -> Result<StructArray> {
    let data: Vec<serde_json::Map<String, Value>> = rows.iter().map(Artifact::data_json).collect();
    if d.fields.is_empty() {
        return Ok(StructArray::new_empty_fields(rows.len(), None));
    }
    let mut cols: Vec<ArrayRef> = Vec::with_capacity(d.fields.len());
    for (name, f) in &d.fields {
        let vals: Vec<Option<&Value>> = data
            .iter()
            .map(|m| m.get(name).filter(|v| !v.is_null()))
            .collect();
        let col: ArrayRef = match f.ty {
            FieldType::String => Arc::new(StringArray::from(
                vals.iter().map(|v| v.map(text)).collect::<Vec<_>>(),
            )),
            FieldType::MediaRef | FieldType::Json => Arc::new(StringArray::from(
                vals.iter()
                    .map(|v| {
                        v.map(|v| {
                            if let Value::String(s) = v {
                                s.clone()
                            } else {
                                v.to_string()
                            }
                        })
                    })
                    .collect::<Vec<_>>(),
            )),
            FieldType::Integer => Arc::new(Int64Array::from(
                vals.iter()
                    .map(|v| v.and_then(crate::case::coerce_i64))
                    .collect::<Vec<_>>(),
            )),
            FieldType::Float => Arc::new(Float64Array::from(
                vals.iter()
                    .map(|v| v.and_then(Value::as_f64))
                    .collect::<Vec<_>>(),
            )),
            FieldType::Boolean => Arc::new(BooleanArray::from(
                vals.iter()
                    .map(|v| v.and_then(crate::case::coerce_bool))
                    .collect::<Vec<_>>(),
            )),
            FieldType::Datetime => Arc::new(
                TimestampNanosecondArray::from(
                    vals.iter()
                        .map(|v| v.and_then(Value::as_str).and_then(crate::time::parse_iso))
                        .collect::<Vec<_>>(),
                )
                .with_timezone("UTC"),
            ),
            FieldType::Blob => {
                let present: Vec<bool> = vals
                    .iter()
                    .map(|v| v.is_some_and(Value::is_object))
                    .collect();
                let len = Int64Array::from(
                    vals.iter()
                        .map(|v| v.and_then(|v| v.get("len")).and_then(Value::as_i64))
                        .collect::<Vec<_>>(),
                );
                let sha = StringArray::from(
                    vals.iter()
                        .map(|v| v.and_then(|v| v.get("sha256")).and_then(Value::as_str))
                        .collect::<Vec<_>>(),
                );
                Arc::new(StructArray::try_new(
                    blob_fields(),
                    vec![Arc::new(len), Arc::new(sha)],
                    Some(NullBuffer::from(present)),
                )?)
            }
        };
        cols.push(col);
    }
    Ok(StructArray::try_new(data_fields(d), cols, None)?)
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
