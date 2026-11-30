//! Diagnostic projection of [`AiError`] (ADR 0090 §6, ADR 0091 phase 2).

use crate::AiError;
use flown6_log::{Diagnostic, EventCode, Field};

pub mod codes {
    flown6_log::codes! {
        INPUT = "ai.input", "invalid input";
        SERVICE = "ai.service", "AI service error";
        AUDIO = "ai.audio", "audio not decodable";
        MODEL = "ai.model", "model error";
        CANCELLED = "ai.cancelled", "cancelled";
        IO = "ai.io", "I/O error";
        SQL = "ai.sql", "SQLite error";
        MODEL_DOWNLOAD_RETRY = "ai.model_download_retry", "model download failed, retrying";
        SETTINGS_WARNING = "ai.settings_warning", "AI settings file needs attention";
    }
}

impl Diagnostic for AiError {
    fn code(&self) -> EventCode {
        match self {
            AiError::Input(_) => codes::INPUT,
            AiError::Service(_) => codes::SERVICE,
            AiError::Audio(_) => codes::AUDIO,
            AiError::Model(_) => codes::MODEL,
            AiError::Cancelled => codes::CANCELLED,
            AiError::Io(_) => codes::IO,
            AiError::Case(e) => e.code(),
            AiError::Sql(_) => codes::SQL,
            AiError::Net(e) => e.code(),
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            AiError::Case(e) => e.fields(out),
            AiError::Net(e) => e.fields(out),
            _ => {}
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            AiError::Io(e) => Some(e),
            AiError::Sql(e) => Some(e),
            AiError::Case(e) => e.cause(),
            AiError::Net(e) => e.cause(),
            _ => None,
        }
    }
}
