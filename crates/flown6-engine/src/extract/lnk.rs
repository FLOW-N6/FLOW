//! lnk extractor (ADR 0039): shell links (`.lnk`) and jump lists
//! (`*.automaticDestinations-ms`), see [`crate::lnk`].
//!
//! A `.lnk` yields one row, a jump list one row per `DestList` entry (with the content of
//! the associated link). Columns: `target_path`, `arguments`, `working_dir`, `description`,
//! `relative_path`, `icon`, `target_created`/`target_accessed`/`target_modified` (FILETIME, 0 =
//! unknown), `target_size`, `drive_type`, `volume_serial`, `volume_label`, `network_share`,
//! `machine_id`, `lnk_created`/`lnk_modified` (Unix seconds of the link file itself); for jump lists
//! additionally `entry`, `last_access` (FILETIME), `access_count`, `pinned`, `dest_path` (path as
//! per DestList) and `app_id` (file name before the dot).

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::lnk::{self, Lnk};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct LnkExtractor;

const MAX: u64 = 64 << 20;

fn text(v: &Option<String>) -> Value {
    v.clone().map_or(Value::Null, Value::Text)
}

fn link_fields(l: &Lnk, m: &mut IndexMap<String, Value>) {
    m.insert("target_path".into(), text(&l.target_path));
    m.insert("arguments".into(), text(&l.arguments));
    m.insert("working_dir".into(), text(&l.working_dir));
    m.insert("description".into(), text(&l.description));
    m.insert("relative_path".into(), text(&l.relative_path));
    m.insert("icon".into(), text(&l.icon));
    m.insert("target_created".into(), Value::Int(l.target_created as i64));
    m.insert(
        "target_accessed".into(),
        Value::Int(l.target_accessed as i64),
    );
    m.insert(
        "target_modified".into(),
        Value::Int(l.target_modified as i64),
    );
    m.insert("target_size".into(), Value::Int(i64::from(l.target_size)));
    m.insert(
        "target_attributes".into(),
        Value::Int(i64::from(l.attributes)),
    );
    m.insert(
        "drive_type".into(),
        l.drive_type
            .map_or(Value::Null, |d| Value::Int(i64::from(d))),
    );
    m.insert("volume_serial".into(), text(&l.volume_serial));
    m.insert("volume_label".into(), text(&l.volume_label));
    m.insert("network_share".into(), text(&l.network_share));
    m.insert("machine_id".into(), text(&l.machine_id));
}

impl Extractor for LnkExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX {
            return Err(ExtractError::TooLarge {
                kind: "lnk",
                size: ctx.entry.size,
                limit: MAX,
            });
        }
        let data = read_all(file, "lnk", ctx.entry.size)?;
        // Empty (e.g. deleted file without content) or only zeros (content no longer there): nothing to read.
        if data.iter().all(|&b| b == 0) {
            return Ok(());
        }
        let own = |m: &mut IndexMap<String, Value>| {
            m.insert(
                "lnk_created".into(),
                ctx.entry.btime.map_or(Value::Null, Value::Int),
            );
            m.insert(
                "lnk_modified".into(),
                ctx.entry.mtime.map_or(Value::Null, Value::Int),
            );
        };
        if lnk::is_lnk(&data) {
            let l = lnk::parse(&data).map_err(|e| ExtractError::format("lnk", e))?;
            let mut m = IndexMap::new();
            link_fields(&l, &mut m);
            own(&mut m);
            return emit(Row {
                source_ref: "lnk".into(),
                node: Value::Map(m),
                key: None,
                index: Some(0),
            });
        }
        let streams = lnk::cfb_streams(&data).map_err(|e| ExtractError::format("lnk", e))?;
        let dest = streams
            .iter()
            .find(|s| s.name == "DestList")
            .map(|s| lnk::destlist(&s.data))
            .unwrap_or_default();
        let app_id = ctx
            .entry
            .path
            .rsplit('/')
            .next()
            .and_then(|n| n.split('.').next())
            .unwrap_or("")
            .to_string();
        for (i, e) in dest.iter().enumerate() {
            let mut m = IndexMap::new();
            let name = format!("{:x}", e.entry);
            let link = streams
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(&name))
                .and_then(|s| lnk::parse(&s.data).ok())
                .unwrap_or_default();
            link_fields(&link, &mut m);
            own(&mut m);
            m.insert("entry".into(), Value::Int(i64::from(e.entry)));
            m.insert("last_access".into(), Value::Int(e.last_access as i64));
            m.insert("access_count".into(), Value::Int(i64::from(e.access_count)));
            m.insert("pinned".into(), Value::Bool(e.pinned));
            m.insert("dest_path".into(), Value::Text(e.path.clone()));
            m.insert("hostname".into(), Value::Text(e.hostname.clone()));
            m.insert("app_id".into(), Value::Text(app_id.clone()));
            emit(Row {
                source_ref: format!("destlist:{name}"),
                node: Value::Map(m),
                key: None,
                index: Some(i),
            })?;
        }
        Ok(())
    }
}
