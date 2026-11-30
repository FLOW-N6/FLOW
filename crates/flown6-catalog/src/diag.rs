//! Diagnostic projection of the errors of this crate (ADR 0090 §6, ADR 0091 phase 2).

use crate::findings::FindingsError;
use crate::glob::GlobError;
use crate::load::CatalogError;
use crate::sql::SqlError;
use crate::truth::TruthError;
use flown6_log::{Diagnostic, EventCode, Field, tech};

pub mod codes {
    flown6_log::codes! {
        FINDINGS_IO = "catalog.findings_io", "findings file could not be read";
        FINDINGS_PARSE = "catalog.findings_parse", "findings file is invalid";
        GLOB_EMPTY = "catalog.glob_empty", "path_glob is empty";
        GLOB_ESCAPES = "catalog.glob_escapes", "path_glob is absolute or leaves its folder";
        GLOB_CLASS = "catalog.glob_class", "incomplete character class in path_glob";
        GLOB_BRACES = "catalog.glob_braces", "incomplete or nested alternative in path_glob";
        IO = "catalog.io", "catalog file could not be read";
        INVALID = "catalog.invalid", "invalid description file";
        NO_CATALOG = "catalog.not_found", "catalog folder not found";
        TOO_NEW = "catalog.too_new", "description file needs a newer program";
        SQL_EMPTY = "catalog.sql_empty", "query is empty";
        SQL_MULTIPLE = "catalog.sql_multiple", "query has more than one statement";
        SQL_NOT_SELECT = "catalog.sql_not_select", "query is not SELECT or WITH";
        SQL_FORBIDDEN = "catalog.sql_forbidden", "query contains a forbidden keyword";
        SQL_FORBIDDEN_FUNCTION = "catalog.sql_forbidden_function", "query calls a function that is not permitted";
        SQL_UNTERMINATED = "catalog.sql_unterminated", "query has an unterminated literal or comment";
        TRUTH_IO = "catalog.truth_io", "ground truth could not be read";
        TRUTH_PARSE = "catalog.truth_parse", "ground truth is invalid";
        LOCAL_WARNING = "catalog.local_warning", "local catalog needs attention";
    }
}

impl Diagnostic for FindingsError {
    fn code(&self) -> EventCode {
        match self {
            FindingsError::Io(..) => codes::FINDINGS_IO,
            FindingsError::Parse(..) => codes::FINDINGS_PARSE,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let FindingsError::Parse(_, line, _) = self {
            out.push(Field::new("line", tech(*line)));
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            FindingsError::Io(_, e) => Some(e),
            FindingsError::Parse(..) => None,
        }
    }
}

impl Diagnostic for GlobError {
    fn code(&self) -> EventCode {
        match self {
            GlobError::Empty => codes::GLOB_EMPTY,
            GlobError::Escapes(_) => codes::GLOB_ESCAPES,
            GlobError::Class(_) => codes::GLOB_CLASS,
            GlobError::Braces(_) => codes::GLOB_BRACES,
        }
    }
}

impl Diagnostic for CatalogError {
    fn code(&self) -> EventCode {
        match self {
            CatalogError::Io { .. } => codes::IO,
            CatalogError::Invalid { .. } => codes::INVALID,
            CatalogError::NoCatalog(_) => codes::NO_CATALOG,
            CatalogError::TooNew { .. } => codes::TOO_NEW,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let CatalogError::Invalid { issues, .. } = self {
            out.push(Field::new("issues", tech(issues.len())));
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            CatalogError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl Diagnostic for SqlError {
    fn code(&self) -> EventCode {
        match self {
            SqlError::Empty => codes::SQL_EMPTY,
            SqlError::Multiple => codes::SQL_MULTIPLE,
            SqlError::NotSelect(_) => codes::SQL_NOT_SELECT,
            SqlError::Forbidden(_) => codes::SQL_FORBIDDEN,
            SqlError::ForbiddenFunction(_) => codes::SQL_FORBIDDEN_FUNCTION,
            SqlError::Unterminated => codes::SQL_UNTERMINATED,
        }
    }
}

impl Diagnostic for TruthError {
    fn code(&self) -> EventCode {
        match self {
            TruthError::Io(..) => codes::TRUTH_IO,
            TruthError::Parse { .. } => codes::TRUTH_PARSE,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let TruthError::Parse { line, .. } = self {
            out.push(Field::new("line", tech(*line)));
        }
    }

    fn cause(&self) -> Option<&dyn Diagnostic> {
        match self {
            TruthError::Io(_, e) => Some(e),
            TruthError::Parse { .. } => None,
        }
    }
}
