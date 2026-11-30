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
        AI_MODEL_INSTALLED = "view.ai_model_installed", "AI model installed";
        ACTIVITY_LOG_FAILED = "view.activity_log_failed", "action not recorded in the activity log";
        CARVING_FILTER_FALLBACK = "view.carving_filter_fallback", "carved artifacts outside the expected ID ranges, filter falls back";
        CARVING_CHECK_FAILED = "view.carving_check_failed", "cross-check of the carving filter failed";
        WEAK_TOKEN = "view.weak_token", "local token from the environment ignored";
        BROWSER_OPEN_FAILED = "view.browser_open_failed", "browser could not be opened";
        SIDECAR_WARNING = "view.sidecar_warning", "warning about the sidecar of the case";
        RELATIONS_WARMUP_FAILED = "view.relations_warmup_failed", "warm-up of the relations failed";
        PDF_FONT_FALLBACK = "view.pdf_font_fallback", "PDF report falls back to Helvetica";
        SIMILARITY_FAILED = "view.similarity_failed", "similarity index failed";
        FFMPEG_INSTALLED = "view.ffmpeg_installed", "ffmpeg installed";
        VERIFY_FINDINGS_NOT_KEPT = "view.verify_findings_not_kept", "verification findings not kept in the sidecar";
        VERIFY_MEDIA_STORE_FAILED = "view.verify_media_store_failed", "verification of the media store failed";
        LIST_MATCH_FAILED = "view.list_match_failed", "list matching failed";
        BROWSER_ACCESS_LISTENING = "net.browser_listening", "browser access listening";
        BROWSER_ACCESS_FAILED = "net.browser_failed", "browser access could not start";
        BROWSER_CERT_FALLBACK = "net.browser_cert_fallback", "own certificate not created, using the node certificate";
        DIRECTORY_RECHECK_FAILED = "net.directory_recheck_failed", "looking up a signed-in person again failed";
        DIRECTORY_UNAVAILABLE = "net.directory_unavailable", "directory server unavailable";
        EXHIBIT_ADDED = "net.exhibit_added", "exhibit added on the node";
        EXHIBIT_NOT_ADDED = "net.exhibit_not_added", "exhibit not added on the node";
        RESTORE_FAILED = "net.restore_failed", "node could not restore a file";
        PAIRING_THROTTLED = "net.pairing_throttled", "pairing attempt throttled";
        PAIRING_REFUSED = "net.pairing_refused", "pairing refused (wrong code)";
        PAIRED = "net.paired", "orchestrator paired";
        SERVER_FAILED = "net.server_failed", "server could not start";
        /// A helper program whose output is discarded ended unsuccessfully; fields: tool.
        CHILD_FAILED = "view.child_failed", "helper program ended unsuccessfully";
        /// Opening a record or a media file could not be recorded in the activity log.
        VIEW_NOT_RECORDED = "view.view_not_recorded", "viewing not recorded in the activity log";
        /// A line of the node audit log could not be written.
        NODE_AUDIT_FAILED = "net.node_audit_failed", "node audit log not written";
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
