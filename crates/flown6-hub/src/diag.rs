//! Diagnostic projection of [`SubmitError`] (ADR 0090 §6, ADR 0091 phase 2).

use crate::SubmitError;
use flown6_log::{Diagnostic, EventCode};

pub mod codes {
    flown6_log::codes! {
        VALIDATION = "hub.validation", "invalid submission";
        ID_CONFLICT = "hub.id_conflict", "ID already stored with different content";
        ALIAS_TAKEN = "hub.alias_taken", "alias belongs to another reviewer";
        REVOKED = "hub.revoked", "reviewer key revoked";
        PENDING_LIMIT = "hub.pending_limit", "too many pending submissions";
        RATE_LIMITED = "hub.rate_limited", "too many submissions";
        DB = "hub.db", "database error";
        INTERNAL = "hub.internal", "internal error in a request";
    }
}

impl Diagnostic for SubmitError {
    fn code(&self) -> EventCode {
        match self {
            SubmitError::Validation(_) => codes::VALIDATION,
            SubmitError::IdConflict(_) => codes::ID_CONFLICT,
            SubmitError::AliasTaken(_) => codes::ALIAS_TAKEN,
            SubmitError::Revoked => codes::REVOKED,
            SubmitError::PendingLimit(_) => codes::PENDING_LIMIT,
            SubmitError::RateLimited => codes::RATE_LIMITED,
            SubmitError::Db(_) => codes::DB,
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            SubmitError::Db(e) => Some(e),
            _ => None,
        }
    }
}
