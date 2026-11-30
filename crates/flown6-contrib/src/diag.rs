//! Diagnostic projection of [`ContribError`] (ADR 0090 §6, ADR 0091 phase 2).

use crate::ContribError;
use flown6_log::{Diagnostic, EventCode};

pub mod codes {
    flown6_log::codes! {
        INPUT = "contrib.input", "invalid input";
        VALIDATION = "contrib.validation", "validation failed";
        ABORT = "contrib.abort", "cancelled by the user";
        INTERNAL = "contrib.internal", "internal error";
        NO_SANDBOX = "contrib.no_sandbox", "network isolation not used, network guard only";
    }
}

impl Diagnostic for ContribError {
    fn code(&self) -> EventCode {
        match self {
            ContribError::Input(_) => codes::INPUT,
            ContribError::Validation(_) => codes::VALIDATION,
            ContribError::Abort(_) => codes::ABORT,
            ContribError::Internal(_) => codes::INTERNAL,
        }
    }
}
