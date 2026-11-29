//! Diagnostic projection of the errors of this crate (ADR 0090 §6, ADR 0091 phase 2).

use crate::ViewError;
use crate::pmtiles::PmError;
use flown6_log::{Diagnostic, EventCode, Field};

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
