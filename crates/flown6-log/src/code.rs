//! Stable event codes (ADR 0090 §1).
//!
//! A code is never reused or renamed: it is the key for documentation, for finding duplicate
//! issues and for diagnostic reports. Every crate declares its codes with [`codes!`](crate::codes)
//! in one place; the macro also produces `ALL` for the generated event list (`docs/events.md`).

use std::fmt;

/// Severity of an event. Records that belong to the evidence (evidence record, audit log) have no
/// levels; levels only filter the diagnostic log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
            Level::Debug => "debug",
        }
    }

    pub(crate) fn from_u8(v: u8) -> Level {
        match v {
            1 => Level::Error,
            2 => Level::Warn,
            4 => Level::Debug,
            _ => Level::Info,
        }
    }
}

/// A stable code with its English message. The message never carries data; data goes into fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EventCode {
    pub code: &'static str,
    pub message: &'static str,
}

impl fmt::Display for EventCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code)
    }
}

/// Declares event codes as constants plus `ALL`:
///
/// ```
/// pub mod codes {
///     flown6_log::codes! {
///         /// A file could not be read.
///         READ_FAILED = "example.read_failed", "file could not be read";
///     }
/// }
/// assert_eq!(codes::READ_FAILED.code, "example.read_failed");
/// assert_eq!(codes::ALL.len(), 1);
/// ```
#[macro_export]
macro_rules! codes {
    ($( $(#[$m:meta])* $name:ident = $code:literal, $msg:literal; )*) => {
        $(
            $(#[$m])*
            pub const $name: $crate::EventCode = $crate::EventCode { code: $code, message: $msg };
        )*
        /// Every code of this module, for the generated event list.
        #[allow(dead_code)]
        pub const ALL: &[$crate::EventCode] = &[$($name),*];
    };
}

/// Codes of the logging layer itself.
pub mod codes {
    crate::codes! {
        /// A program started; fields: program, version, os, arch.
        PROGRAM_START = "log.program_start", "program started";
        /// The log folder cannot be written; only the in-memory ring buffer is used.
        DIR_UNWRITABLE = "log.dir_unwritable", "log folder not writable, keeping events in memory only";
        /// A panic; fields: location only, never the message.
        PANIC = "log.panic", "internal error (panic)";
        /// A span ended; fields: span name, duration (debug level).
        SPAN_END = "log.span_end", "span ended";
        /// Debug logging was switched on for a limited time.
        DEBUG_ON = "log.debug_on", "debug logging switched on";
        /// An error without its own code (wrapped foreign error).
        FOREIGN_ERROR = "log.foreign_error", "error of a library";
        /// An I/O error; fields: kind, os code.
        IO_ERROR = "log.io_error", "I/O error";
        /// A SQLite error; fields: result code.
        SQLITE_ERROR = "log.sqlite_error", "SQLite error";
        /// An event from the web frontend; fields: component, location.
        FRONTEND_ERROR = "log.frontend_error", "error in the user interface";
    }
}
