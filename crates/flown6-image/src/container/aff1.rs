//! AFF1 (AFFLIB): detection only. The AFFLIB license contains BSD-4-clause-style
//! advertising clauses and is therefore not compatible with AGPL-3.0 (see
//! `docs/decisions/0002-image-libraries.md`); a custom implementation is not worth it for this
//! obsolete format. Users convert to raw, e.g. with `affconvert -r`.

use crate::ImageError;

/// Signature at the start of the file: `AFF10\r\n\0`.
pub const SIGNATURE: &[u8] = b"AFF10\r\n\0";

pub fn is_aff1(head: &[u8]) -> bool {
    head.starts_with(SIGNATURE)
}

pub fn unsupported(path: &std::path::Path) -> ImageError {
    ImageError::Unsupported(format!(
        "AFF1 (AFFLIB) is not read for licensing reasons: {} – please convert to raw, e.g. `affconvert -r {}` (or `affcat image.aff > image.raw`)",
        path.display(),
        path.display()
    ))
}
