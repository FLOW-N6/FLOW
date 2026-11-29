//! Diagnostic projection of the errors of this crate (ADR 0090 §6, ADR 0091 phase 2).

use crate::CaseError;
use crate::verification::format::FormatError;
use crate::verification::reviewer::StoreError;
use flown6_log::{Diagnostic, EventCode, Field, tech};

pub mod codes {
    flown6_log::codes! {
        SQL = "case.sql", "SQLite error in the case file";
        IO = "case.io", "I/O error on the case file";
        NOT_A_CASE = "case.not_a_case", "not a FLOW case file";
        TOO_NEW = "case.too_new", "case file schema newer than this program";
        OTHER = "case.other", "case file error";
        INPUT = "case.input", "invalid input";
        CANCELLED = "case.cancelled", "cancelled";
        FORMAT_INVALID = "case.verification_invalid", "invalid verification submission";
        FORMAT_SIGNATURE = "case.verification_signature", "invalid signature of a verification submission";
        STORE_OTHER = "case.verification_store", "verification store error";
        /// Entries of the activity log could not be sealed when the sidecar was closed.
        SEAL_FAILED = "case.seal_failed", "activity log not sealed on close";
    }
}

impl Diagnostic for CaseError {
    fn code(&self) -> EventCode {
        match self {
            CaseError::Sql(_) => codes::SQL,
            CaseError::Io(_) => codes::IO,
            CaseError::NotACase(_) => codes::NOT_A_CASE,
            CaseError::TooNew { .. } => codes::TOO_NEW,
            CaseError::Other(_) => codes::OTHER,
            CaseError::Input(_) => codes::INPUT,
            CaseError::Cancelled => codes::CANCELLED,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let CaseError::TooNew { found, known } = self {
            out.push(Field::new("found", tech(*found)));
            out.push(Field::new("known", tech(*known)));
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            CaseError::Sql(e) => Some(e),
            CaseError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl Diagnostic for FormatError {
    fn code(&self) -> EventCode {
        match self {
            FormatError::Invalid(_) => codes::FORMAT_INVALID,
            FormatError::BadSignature => codes::FORMAT_SIGNATURE,
        }
    }
}

impl Diagnostic for StoreError {
    fn code(&self) -> EventCode {
        match self {
            StoreError::Format(e) => e.code(),
            StoreError::Io(_) => codes::IO,
            StoreError::Other(_) => codes::STORE_OTHER,
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            StoreError::Io(e) => Some(e),
            _ => None,
        }
    }
}
