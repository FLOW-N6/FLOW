//! shimcache extractor (ADR 0044): AppCompatCache from the SYSTEM hive, see [`crate::shimcache`].
//!
//! Opens the hive (with `.LOG1`/`.LOG2` if the hive is dirty), searches every ControlSet for the value
//! `…\Control\Session Manager\AppCompatCache\AppCompatCache` and yields one row per cached
//! executable. Columns: `path`, `last_modified` (FILETIME), `position`,
//! `executed` (Windows 7/8 only), `source_key`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::registry::RegData;
use crate::shimcache;
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct ShimcacheExtractor;

const MAX_HIVE: u64 = 512 << 20;

impl Extractor for ShimcacheExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX_HIVE {
            return Err(ExtractError::TooLarge {
                kind: "shimcache",
                size: ctx.entry.size,
                limit: MAX_HIVE,
            });
        }
        // The same hive as for the registry descriptions of the SYSTEM hive: read once.
        let loaded = super::registry::load(file, ctx, "shimcache")?;
        let Some(hive) = loaded.hive("shimcache")? else {
            return Ok(());
        };
        // Search all ControlSets: the key ends in `Session Manager\AppCompatCache` with the
        // value `AppCompatCache`. Values are read only there.
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        let mut want = |path: &str| {
            path.to_lowercase()
                .ends_with("session manager\\appcompatcache")
        };
        let damage = hive.walk_where(&mut want, &mut |k| {
            for v in &k.values {
                if v.name.eq_ignore_ascii_case("AppCompatCache") {
                    if let RegData::Bytes(_) = v.data {
                        blobs.push((k.path.clone(), v.raw.clone()));
                    } else if !v.raw.is_empty() {
                        blobs.push((k.path.clone(), v.raw.clone()));
                    }
                }
            }
        });
        super::registry::note_damage(ctx, damage);
        let mut idx = 0usize;
        for (keypath, blob) in &blobs {
            let (entries, note) = shimcache::parse_noted(blob);
            if let Some(n) = note {
                ctx.report
                    .borrow_mut()
                    .note(format!("ShimCache {keypath}: {n}"));
            }
            for e in entries {
                let mut m = IndexMap::new();
                m.insert("path".into(), Value::Text(e.path.clone()));
                m.insert("last_modified".into(), Value::Int(e.last_modified as i64));
                m.insert("position".into(), Value::Int(i64::from(e.position)));
                m.insert(
                    "executed".into(),
                    e.executed.map_or(Value::Null, Value::Bool),
                );
                m.insert("source_key".into(), Value::Text(keypath.clone()));
                emit(Row {
                    source_ref: format!("shimcache:{idx}"),
                    node: Value::Map(m),
                    key: None,
                    index: Some(idx),
                })?;
                idx += 1;
            }
        }
        Ok(())
    }
}
