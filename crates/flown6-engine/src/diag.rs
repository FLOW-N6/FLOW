//! Diagnostic projection of the errors of this crate (ADR 0090 §6, ADR 0091 phase 2).

use crate::ese::EseError;
use crate::extract::ExtractError;
use crate::inspect::ToolError;
use crate::runner::EngineError;
use crate::time::TimeError;
use crate::value::PathError;
use flown6_log::{Diagnostic, EventCode, Field, tech};

pub mod codes {
    flown6_log::codes! {
        ESE_IO = "engine.ese_io", "I/O error reading an ESE database";
        ESE_FORMAT = "engine.ese_format", "not an ESE database";
        ESE_NO_TABLE = "engine.ese_no_table", "table not found in ESE database";
        EXTRACT_IMAGE = "engine.extract_image", "image error during extraction";
        EXTRACT_IO = "engine.extract_io", "I/O error during extraction";
        EXTRACT_SQL = "engine.extract_sql", "SQLite error during extraction";
        EXTRACT_QUERY = "engine.extract_query", "query rejected";
        EXTRACT_UNCOVERED = "engine.extract_uncovered", "structure not covered";
        EXTRACT_FORMAT = "engine.extract_format", "file format error";
        EXTRACT_TOO_LARGE = "engine.extract_too_large", "file too large for its decoder";
        TOOL_NOT_FOUND = "engine.tool_not_found", "file not in the image";
        TOOL_UNSUPPORTED = "engine.tool_unsupported", "file type not supported here";
        TOOL_OTHER = "engine.tool_other", "inspection error";
        ENGINE_IO = "engine.io", "I/O error in the run";
        ENGINE_OTHER = "engine.other", "run error";
        ENGINE_CANCELLED = "engine.cancelled", "run cancelled";
        TIME_NOT_NUMERIC = "engine.time_not_numeric", "time value is not a number";
        TIME_BAD_ISO = "engine.time_bad_iso", "time value is not ISO 8601";
        TIME_OUT_OF_RANGE = "engine.time_out_of_range", "point in time outside year 1..9999";
        TIME_BAD_ZONE = "engine.time_bad_zone", "time zone value is not an offset";
        PATH = "engine.path", "invalid value path";
    }
}

impl Diagnostic for EseError {
    fn code(&self) -> EventCode {
        match self {
            EseError::Io(_) => codes::ESE_IO,
            EseError::Format(_) => codes::ESE_FORMAT,
            EseError::NoTable(_) => codes::ESE_NO_TABLE,
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            EseError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl Diagnostic for ExtractError {
    fn code(&self) -> EventCode {
        match self {
            ExtractError::Image(_) => codes::EXTRACT_IMAGE,
            ExtractError::Io(_) => codes::EXTRACT_IO,
            ExtractError::Sql(_) => codes::EXTRACT_SQL,
            ExtractError::Query(_) => codes::EXTRACT_QUERY,
            ExtractError::Uncovered(_) => codes::EXTRACT_UNCOVERED,
            ExtractError::Format { .. } => codes::EXTRACT_FORMAT,
            ExtractError::TooLarge { .. } => codes::EXTRACT_TOO_LARGE,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            ExtractError::Format { kind, .. } => out.push(Field::new("kind", tech(*kind))),
            ExtractError::TooLarge { kind, size, limit } => {
                out.push(Field::new("kind", tech(*kind)));
                out.push(Field::new("size", tech(*size)));
                out.push(Field::new("limit", tech(*limit)));
            }
            _ => {}
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            ExtractError::Image(e) => Some(e),
            ExtractError::Io(e) => Some(e),
            ExtractError::Sql(e) => Some(e),
            _ => None,
        }
    }
}

impl Diagnostic for ToolError {
    fn code(&self) -> EventCode {
        match self {
            ToolError::NotFound(_) => codes::TOOL_NOT_FOUND,
            ToolError::Extract(e) => e.code(),
            ToolError::Sql(_) => codes::EXTRACT_SQL,
            ToolError::Image(e) => e.code(),
            ToolError::Io(_) => codes::EXTRACT_IO,
            ToolError::Unsupported(_) => codes::TOOL_UNSUPPORTED,
            ToolError::Other(_) => codes::TOOL_OTHER,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            ToolError::Extract(e) => e.fields(out),
            ToolError::Image(e) => e.fields(out),
            _ => {}
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            ToolError::Extract(e) => e.cause(),
            ToolError::Image(e) => e.cause(),
            ToolError::Sql(e) => Some(e),
            ToolError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl Diagnostic for EngineError {
    fn code(&self) -> EventCode {
        match self {
            EngineError::Image(e) => e.code(),
            EngineError::Case(e) => e.code(),
            EngineError::Catalog(e) => e.code(),
            EngineError::Io(_) => codes::ENGINE_IO,
            EngineError::Other(_) => codes::ENGINE_OTHER,
            EngineError::Cancelled => codes::ENGINE_CANCELLED,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            EngineError::Image(e) => e.fields(out),
            EngineError::Case(e) => e.fields(out),
            EngineError::Catalog(e) => e.fields(out),
            _ => {}
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            EngineError::Image(e) => e.cause(),
            EngineError::Case(e) => e.cause(),
            EngineError::Catalog(e) => e.cause(),
            EngineError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl Diagnostic for TimeError {
    fn code(&self) -> EventCode {
        match self {
            TimeError::NotNumeric(_) => codes::TIME_NOT_NUMERIC,
            TimeError::BadIso(_) => codes::TIME_BAD_ISO,
            TimeError::OutOfRange => codes::TIME_OUT_OF_RANGE,
            TimeError::BadZone(_) => codes::TIME_BAD_ZONE,
        }
    }
}

impl Diagnostic for PathError {
    fn code(&self) -> EventCode {
        codes::PATH
    }
}
