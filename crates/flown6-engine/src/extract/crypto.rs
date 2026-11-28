//! crypto extractor (ADR 0040): cryptographic artifacts – encrypted containers, keys and
//! messages. See [`crate::crypto`]. Each object in the file yields one row; a keybox or
//! a keyring with several keys/user IDs yields several rows.
//!
//! Columns: `format`, `tool`, `version`, `key_id`, `fingerprint`, `algorithm`, `user_id`, `email`,
//! `created`/`expires` (Unix seconds, 0/None = unknown), `is_secret`, `encryption`, `keygrip`,
//! `protected`, `identifier`, `recovery_key`, `summary`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::crypto::{self, Record};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct CryptoExtractor;

const MAX: u64 = 64 << 20;

fn opt_text(v: &Option<String>) -> Value {
    v.clone().map_or(Value::Null, Value::Text)
}

fn opt_int(v: Option<i64>) -> Value {
    v.map_or(Value::Null, Value::Int)
}

fn opt_bool(v: Option<bool>) -> Value {
    v.map_or(Value::Null, Value::Bool)
}

fn row_map(r: &Record) -> IndexMap<String, Value> {
    let mut m = IndexMap::new();
    m.insert("format".into(), Value::Text(r.format.into()));
    m.insert("tool".into(), opt_text(&r.tool));
    m.insert("version".into(), opt_int(r.version));
    m.insert("key_id".into(), opt_text(&r.key_id));
    m.insert("fingerprint".into(), opt_text(&r.fingerprint));
    m.insert("algorithm".into(), opt_text(&r.algorithm));
    m.insert("user_id".into(), opt_text(&r.user_id));
    m.insert("email".into(), opt_text(&r.email));
    m.insert("created".into(), opt_int(r.created));
    m.insert("expires".into(), opt_int(r.expires));
    m.insert("is_secret".into(), opt_bool(r.is_secret));
    m.insert("encryption".into(), opt_text(&r.encryption));
    m.insert("keygrip".into(), opt_text(&r.keygrip));
    m.insert("protected".into(), opt_bool(r.protected));
    m.insert("identifier".into(), opt_text(&r.identifier));
    m.insert("recovery_key".into(), opt_text(&r.recovery_key));
    m.insert("summary".into(), opt_text(&r.summary));
    m
}

impl Extractor for CryptoExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX {
            return Err(ExtractError::TooLarge {
                kind: "crypto",
                size: ctx.entry.size,
                limit: MAX,
            });
        }
        let data = read_all(file, "crypto", ctx.entry.size)?;
        let recs = crypto::parse(&ctx.entry.path, &data);
        let name = ctx.entry.path.rsplit('/').next().unwrap_or(&ctx.entry.path);
        for (i, r) in recs.iter().enumerate() {
            let mut m = row_map(r);
            // Display and key column: file name plus running number (unique per file).
            m.insert("item_id".into(), Value::Text(format!("{name}:{i}")));
            emit(Row {
                source_ref: format!("{}:{i}", r.format),
                node: Value::Map(m),
                key: None,
                index: Some(i),
            })?;
        }
        Ok(())
    }
}
