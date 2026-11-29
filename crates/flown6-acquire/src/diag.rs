//! Diagnostic projection of [`AcquireError`] (ADR 0090 §6, ADR 0091 phase 2).

use crate::AcquireError;
use flown6_log::{Diagnostic, EventCode, Field, tech};

pub mod codes {
    flown6_log::codes! {
        INPUT = "acquire.input", "invalid input";
        CANCELLED = "acquire.cancelled", "acquisition cancelled";
        READ = "acquire.read", "read error on the source";
        WRITE = "acquire.write", "writing the image failed";
        VERIFY = "acquire.verify", "verification failed";
        IO = "acquire.io", "I/O error";
        /// An acquisition ended; fields: state, duration, size of the image.
        FINISHED = "acquire.finished", "acquisition ended";
    }
}

impl Diagnostic for AcquireError {
    fn code(&self) -> EventCode {
        match self {
            AcquireError::Input(_) => codes::INPUT,
            AcquireError::Cancelled => codes::CANCELLED,
            AcquireError::Read { .. } => codes::READ,
            AcquireError::Write { .. } => codes::WRITE,
            AcquireError::Verify(_) => codes::VERIFY,
            AcquireError::Io(_) => codes::IO,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        // The offset is a position on the medium, not its content.
        if let AcquireError::Read { offset, .. } = self {
            out.push(Field::new("offset", tech(*offset)));
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            AcquireError::Read { source, .. } | AcquireError::Write { source, .. } => Some(source),
            AcquireError::Io(e) => Some(e),
            _ => None,
        }
    }
}
