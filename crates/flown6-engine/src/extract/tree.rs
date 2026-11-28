//! json extractor.

use super::{Emit, ExtractCtx, ExtractError, Extractor, emit_selected, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;

pub struct JsonExtractor;

impl Extractor for JsonExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let data = read_all(file, "json", ctx.entry.size)?;
        let root = match &spec.cipher {
            Some(c) => match crate::aes_record::chachapoly_decrypt(&data, c, ctx.keychain)
                .map_err(|e| ExtractError::format("chachapoly_record", e))?
            {
                // The encrypted form holds a plist where the plain one had JSON.
                Some(plain) if plain.starts_with(b"bplist") || plain.starts_with(b"<?xml") => {
                    super::plist::parse_plist(&plain)?
                }
                Some(plain) => parse_json(&plain)?,
                None => parse_json(&data)?,
            },
            None => parse_json(&data)?,
        };
        emit_selected(&root, spec.path.as_deref().unwrap_or("$"), emit)
    }
}

pub fn parse_json(data: &[u8]) -> Result<Value, ExtractError> {
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let v: serde_json::Value =
        serde_json::from_slice(data).map_err(|e| ExtractError::format("json", e.to_string()))?;
    Ok(Value::from_json(&v))
}
