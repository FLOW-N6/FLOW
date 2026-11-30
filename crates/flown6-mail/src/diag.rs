//! Diagnostic projection of [`MailError`] (ADR 0090 §6, ADR 0091 phase 2).

use crate::MailError;
use flown6_log::{Diagnostic, EventCode};

pub mod codes {
    flown6_log::codes! {
        IO = "mail.io", "I/O error";
        FORMAT = "mail.format", "mail store format error";
        NOT_FOUND = "mail.not_found", "item not found in the mail store";
    }
}

impl Diagnostic for MailError {
    fn code(&self) -> EventCode {
        match self {
            MailError::Io(_) => codes::IO,
            MailError::Format(_) => codes::FORMAT,
            MailError::NotFound(_) => codes::NOT_FOUND,
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            MailError::Io(e) => Some(e),
            _ => None,
        }
    }
}
