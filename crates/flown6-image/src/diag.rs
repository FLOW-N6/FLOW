//! Diagnostic projection of [`ImageError`] (ADR 0090 §6, ADR 0091 phase 2): codes and technical
//! fields; the texts (paths, names) stay with the user.

use crate::ImageError;
use flown6_log::{Diagnostic, EventCode, Field, tech};

pub mod codes {
    flown6_log::codes! {
        NOT_FOUND = "image.not_found", "image not found";
        NO_SUCH_FILE = "image.no_such_file", "file not in the image";
        UNSUPPORTED = "image.unsupported", "image format not supported";
        ENCRYPTED = "image.encrypted", "image or volume encrypted";
        KEY_REJECTED = "image.key_rejected", "key does not match";
        CORRUPT = "image.corrupt", "damaged or incomplete image";
        IO = "image.io", "I/O error reading the image";
    }
}

impl Diagnostic for ImageError {
    fn code(&self) -> EventCode {
        match self {
            ImageError::NotFound(_) => codes::NOT_FOUND,
            ImageError::NoSuchFile(_) => codes::NO_SUCH_FILE,
            ImageError::Unsupported(_) => codes::UNSUPPORTED,
            ImageError::Encrypted(_) => codes::ENCRYPTED,
            ImageError::KeyRejected(_) => codes::KEY_REJECTED,
            ImageError::Corrupt { .. } => codes::CORRUPT,
            ImageError::Io(_) => codes::IO,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let ImageError::Corrupt { format, .. } = self {
            out.push(Field::new("format", tech(*format)));
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            ImageError::Io(e) => Some(e),
            _ => None,
        }
    }
}
