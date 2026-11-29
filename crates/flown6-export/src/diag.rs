//! Diagnostic projection of [`ExportError`] (ADR 0090 §6, ADR 0091 phase 2).

use crate::ExportError;
use flown6_log::{Diagnostic, EventCode, Field};

pub mod codes {
    flown6_log::codes! {
        SQL = "export.sql", "SQLite error";
        IO = "export.io", "I/O error";
        JSON = "export.json", "JSON error";
        ARROW = "export.arrow", "Arrow error";
        PARQUET = "export.parquet", "Parquet error";
        OUTPUT = "export.output", "invalid output path";
        OTHER = "export.other", "export error";
    }
}

impl Diagnostic for ExportError {
    fn code(&self) -> EventCode {
        match self {
            ExportError::Case(e) => e.code(),
            ExportError::Sql(_) => codes::SQL,
            ExportError::Io(_) => codes::IO,
            ExportError::Json(_) => codes::JSON,
            ExportError::Arrow(_) => codes::ARROW,
            ExportError::Parquet(_) => codes::PARQUET,
            ExportError::Output(_) => codes::OUTPUT,
            ExportError::Other(_) => codes::OTHER,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let ExportError::Case(e) = self {
            e.fields(out);
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            ExportError::Case(e) => e.cause(),
            ExportError::Sql(e) => Some(e),
            ExportError::Io(e) => Some(e),
            ExportError::Json(e) => Some(e),
            _ => None,
        }
    }
}
