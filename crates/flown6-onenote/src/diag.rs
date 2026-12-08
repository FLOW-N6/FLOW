//! Diagnostic projection of [`Error`] (ADR 0090 §6).

use crate::Error;
use flown6_log::{Diagnostic, EventCode};

pub mod codes {
    flown6_log::codes! {
        NOT_ONENOTE = "onenote.not_onenote", "not a OneNote file";
        UNSUPPORTED = "onenote.unsupported", "OneNote file variant not supported";
        FORMAT = "onenote.format", "OneNote file format error";
    }
}

impl Diagnostic for Error {
    fn code(&self) -> EventCode {
        match self {
            Error::NotOneNote => codes::NOT_ONENOTE,
            Error::Unsupported(_) => codes::UNSUPPORTED,
            Error::Format(_) => codes::FORMAT,
        }
    }
}
