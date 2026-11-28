//! prefetch extractor (ADR 0039): one row per prefetch file ([`crate::prefetch`]).
//!
//! Columns: `executable`, `hash`, `version`, `run_count`, `last_run` (FILETIME, most recent
//! execution), `run_times` (list, most recent first), `path` (full path of the executed file from
//! the list of loaded files, if present), `files` (list), `volume_path`,
//! `volume_serial`, `volume_created` (first volume). With `records: "$.run_times[*]"` there is one
//! row per execution (`item`).

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct PrefetchExtractor;

const MAX_PF: u64 = 64 << 20;

impl Extractor for PrefetchExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX_PF {
            return Err(ExtractError::TooLarge {
                kind: "prefetch",
                size: ctx.entry.size,
                limit: MAX_PF,
            });
        }
        let data = read_all(file, "prefetch", ctx.entry.size)?;
        // Empty (e.g. deleted file without content) or only zeros (content no longer there): nothing to read.
        if data.iter().all(|&b| b == 0) {
            return Ok(());
        }
        let p = crate::prefetch::parse(&data).map_err(|e| ExtractError::format("prefetch", e))?;
        let exe_up = format!("\\{}", p.executable.to_uppercase());
        let path = p
            .files
            .iter()
            .find(|f| f.to_uppercase().ends_with(&exe_up))
            .cloned();
        let vol = p.volumes.first();
        let mut m = IndexMap::new();
        m.insert("executable".into(), Value::Text(p.executable.clone()));
        m.insert("hash".into(), Value::Text(p.hash.clone()));
        m.insert("version".into(), Value::Int(i64::from(p.version)));
        m.insert("run_count".into(), Value::Int(i64::from(p.run_count)));
        m.insert(
            "last_run".into(),
            p.run_times
                .first()
                .map_or(Value::Null, |t| Value::Int(*t as i64)),
        );
        m.insert(
            "run_times".into(),
            Value::List(p.run_times.iter().map(|t| Value::Int(*t as i64)).collect()),
        );
        m.insert("path".into(), path.map_or(Value::Null, Value::Text));
        m.insert(
            "files".into(),
            Value::List(p.files.iter().cloned().map(Value::Text).collect()),
        );
        m.insert(
            "volume_path".into(),
            vol.map_or(Value::Null, |v| Value::Text(v.device_path.clone())),
        );
        m.insert(
            "volume_serial".into(),
            vol.map_or(Value::Null, |v| Value::Text(v.serial.clone())),
        );
        m.insert(
            "volume_created".into(),
            vol.map_or(Value::Null, |v| Value::Int(v.created as i64)),
        );
        emit(Row {
            source_ref: "scca".into(),
            node: Value::Map(m),
            key: None,
            index: Some(0),
        })
    }
}
