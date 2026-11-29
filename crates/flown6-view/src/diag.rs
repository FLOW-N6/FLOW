//! Diagnostic projection of the errors of this crate (ADR 0090 §6, ADR 0091 phase 2).

use crate::ViewError;
use crate::pmtiles::PmError;
use flown6_log::{Diagnostic, EventCode, Field, TechnicalValue, Value, tech};
use std::sync::OnceLock;

pub mod codes {
    flown6_log::codes! {
        SQL = "view.sql", "SQLite error";
        IO = "view.io", "I/O error";
        IMAGE = "view.image", "image error";
        INPUT = "view.input", "invalid input";
        OTHER = "view.other", "viewer error";
        PM_NOT_PMTILES = "view.pmtiles_invalid", "not a PMTiles v3 file";
        PM_COMPRESSION = "view.pmtiles_compression", "unsupported compression of the map file";
        PM_DAMAGED = "view.pmtiles_damaged", "damaged map file";
        PM_IO = "view.pmtiles_io", "I/O error on the map file";
        /// A request ended with a server error; fields: HTTP status, API error code.
        API_ERROR = "view.api_error", "request failed with a server error";
    }
}

impl Diagnostic for ViewError {
    fn code(&self) -> EventCode {
        match self {
            ViewError::Case(e) => e.code(),
            ViewError::Sql(_) => codes::SQL,
            ViewError::Io(_) => codes::IO,
            ViewError::Image(_) => codes::IMAGE,
            ViewError::Input(_) => codes::INPUT,
            ViewError::Other(_) => codes::OTHER,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let ViewError::Case(e) = self {
            e.fields(out);
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            ViewError::Case(e) => e.cause(),
            ViewError::Sql(e) => Some(e),
            ViewError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl Diagnostic for PmError {
    fn code(&self) -> EventCode {
        match self {
            PmError::NotPmtiles => codes::PM_NOT_PMTILES,
            PmError::Compression => codes::PM_COMPRESSION,
            PmError::Damaged(_) => codes::PM_DAMAGED,
            PmError::Io(_) => codes::PM_IO,
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            PmError::Io(e) => Some(e),
            _ => None,
        }
    }
}

/// A file of the embedded web bundle (`index-3f2a1b.js`): compiled into the program, so technical.
/// Constructed only by looking the name up in the bundle.
#[derive(Clone, Copy, Debug)]
pub struct BundleAsset(&'static str);

impl BundleAsset {
    pub fn find(name: &str) -> Option<BundleAsset> {
        static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
        let names = NAMES.get_or_init(|| {
            crate::assets::Assets::iter()
                .filter_map(|p| {
                    let file = p.rsplit('/').next()?.to_string();
                    (file.ends_with(".js") || file.ends_with(".mjs"))
                        .then(|| &*Box::leak(file.into_boxed_str()))
                })
                .collect()
        });
        names.iter().copied().find(|n| *n == name).map(BundleAsset)
    }
}

impl TechnicalValue for BundleAsset {
    fn into_value(self) -> Value {
        Value::Str(self.0.into())
    }
}

/// Report of the web frontend (`web/src/diag.ts`).
#[derive(serde::Deserialize)]
pub struct FrontendReport {
    event: String,
    kind: String,
    file: Option<String>,
    line: Option<u32>,
    col: Option<u32>,
}

/// `POST /api/diag`: records an error of the user interface as `log.frontend_error`. Only values
/// from fixed lists and the bundle go into the log; anything else is dropped.
pub async fn frontend(axum::Json(r): axum::Json<FrontendReport>) -> axum::http::StatusCode {
    let event: &'static str = match r.event.as_str() {
        "error" => "error",
        "rejection" => "rejection",
        "boundary" => "boundary",
        _ => return axum::http::StatusCode::BAD_REQUEST,
    };
    let kind: &'static str = match r.kind.as_str() {
        "Error" => "Error",
        "TypeError" => "TypeError",
        "RangeError" => "RangeError",
        "SyntaxError" => "SyntaxError",
        "ReferenceError" => "ReferenceError",
        "AbortError" => "AbortError",
        "DOMException" => "DOMException",
        _ => "other",
    };
    let mut fields = vec![
        Field::new("event", tech(event)),
        Field::new("kind", tech(kind)),
    ];
    if let Some(a) = r.file.as_deref().and_then(BundleAsset::find) {
        fields.push(Field::new("file", tech(a)));
        if let Some(l) = r.line {
            fields.push(Field::new("line", tech(l)));
        }
        if let Some(c) = r.col {
            fields.push(Field::new("col", tech(c)));
        }
    }
    flown6_log::emit(
        flown6_log::Level::Error,
        flown6_log::codes::FRONTEND_ERROR,
        &fields,
    );
    axum::http::StatusCode::NO_CONTENT
}
