//! crashdump extractor (ADR 0053): one row per crash dump, see [`crate::crashdump`]. Reads
//! selectively with seek (full kernel dumps are gigabytes in size; only the header or the
//! streams of a minidump are needed).
//!
//! Columns: `dump_type` (`kernel`/`user`), `format`, `time_filetime` (kernel), `time_unix` (user),
//! `bugcheck_code`, `bugcheck_name`, `bugcheck_parameters`, `os_build`, `processors`, `process`,
//! `process_name`, `process_id`, `process_created` (Unix), `exception_code`, `exception_name`,
//! `exception_address`, `modules`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::bytes::SeekAt;
use crate::crashdump;
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct CrashdumpExtractor;

fn text(v: Option<String>) -> Value {
    v.map_or(Value::Null, Value::Text)
}

fn int(v: Option<i64>) -> Value {
    v.map_or(Value::Null, Value::Int)
}

impl Extractor for CrashdumpExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        // Minidump streams can be a few MiB; a single read is capped at 16 MiB.
        let mut r = SeekAt::new(file, ctx.entry.size, 16 << 20);
        // Empty or overwritten files (e.g. deleted dumps) yield no row.
        let Some(d) = crashdump::parse(&mut r) else {
            return Ok(());
        };
        let mut m = IndexMap::new();
        m.insert("dump_type".into(), Value::Text(d.dump_type.into()));
        m.insert("format".into(), Value::Text(d.format.into()));
        m.insert("time_filetime".into(), int(d.time_filetime));
        m.insert("time_unix".into(), int(d.time_unix));
        m.insert("bugcheck_code".into(), text(d.bugcheck_code));
        m.insert(
            "bugcheck_name".into(),
            text(d.bugcheck_name.map(str::to_string)),
        );
        m.insert(
            "bugcheck_parameters".into(),
            if d.bugcheck_parameters.is_empty() {
                Value::Null
            } else {
                Value::Text(d.bugcheck_parameters.join(", "))
            },
        );
        m.insert("os_build".into(), int(d.os_build));
        m.insert("processors".into(), int(d.processors));
        let name = d
            .process
            .as_deref()
            .map(|p| p.rsplit(['\\', '/']).next().unwrap_or(p).to_string());
        m.insert("process".into(), text(d.process));
        m.insert("process_name".into(), text(name));
        m.insert("process_id".into(), int(d.process_id));
        m.insert("process_created".into(), int(d.process_created));
        m.insert("exception_code".into(), text(d.exception_code));
        m.insert(
            "exception_name".into(),
            text(d.exception_name.map(str::to_string)),
        );
        m.insert("exception_address".into(), text(d.exception_address));
        m.insert("modules".into(), int(d.modules));
        emit(Row {
            source_ref: d.format.to_string(),
            node: Value::Map(m),
            key: None,
            index: Some(0),
        })?;
        Ok(())
    }
}
