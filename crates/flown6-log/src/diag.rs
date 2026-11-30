//! Diagnostic projection of errors (ADR 0091, phase 2).
//!
//! An error keeps its `Display` for the local user (paths allowed: the user owns the case). Sinks
//! never call `Display`; they get the projection: a stable code and technical fields. Foreign
//! errors contribute their *kind* (`io::ErrorKind`, SQLite result code), never their text.

use crate::class::{Class, Field, IoKind, Value};
use crate::code::{EventCode, Level, codes};
use crate::tech;
use std::borrow::Cow;

/// The diagnostic projection of an error.
pub trait Diagnostic {
    /// Stable code of this error (usually one per enum variant).
    fn code(&self) -> EventCode;

    /// Technical fields (kinds, result codes, sequence numbers). Never paths, never values.
    fn fields(&self, out: &mut Vec<Field>) {
        let _ = out;
    }

    /// The projection of the underlying error, if any.
    fn cause(&self) -> Option<&dyn Diagnostic> {
        None
    }
}

impl Diagnostic for std::io::Error {
    fn code(&self) -> EventCode {
        codes::IO_ERROR
    }

    fn fields(&self, out: &mut Vec<Field>) {
        out.push(Field::new("io_kind", tech(IoKind(self.kind()))));
        if let Some(c) = self.raw_os_error() {
            out.push(Field::new("os_code", tech(c)));
        }
    }
}

impl Diagnostic for serde_json::Error {
    fn code(&self) -> EventCode {
        codes::FOREIGN_ERROR
    }

    fn fields(&self, out: &mut Vec<Field>) {
        let cat = match self.classify() {
            serde_json::error::Category::Io => "json_io",
            serde_json::error::Category::Syntax => "json_syntax",
            serde_json::error::Category::Data => "json_data",
            serde_json::error::Category::Eof => "json_eof",
        };
        out.push(Field::new("kind", tech(cat)));
        out.push(Field::new("line", tech(self.line())));
        out.push(Field::new("column", tech(self.column())));
    }
}

#[cfg(feature = "sqlite")]
impl Diagnostic for rusqlite::Error {
    fn code(&self) -> EventCode {
        codes::SQLITE_ERROR
    }

    fn fields(&self, out: &mut Vec<Field>) {
        use rusqlite::Error as E;
        let kind: &'static str = match self {
            E::SqliteFailure(..) => "sqlite_failure",
            E::SqliteSingleThreadedMode => "single_threaded",
            E::FromSqlConversionFailure(..) => "from_sql_conversion",
            E::IntegralValueOutOfRange(..) => "integral_out_of_range",
            E::Utf8Error(..) => "utf8",
            E::NulError(..) => "nul",
            E::InvalidParameterName(..) => "invalid_parameter_name",
            E::InvalidPath(..) => "invalid_path",
            E::ExecuteReturnedResults => "execute_returned_results",
            E::QueryReturnedNoRows => "no_rows",
            E::InvalidColumnIndex(..) => "invalid_column_index",
            E::InvalidColumnName(..) => "invalid_column_name",
            E::InvalidColumnType(..) => "invalid_column_type",
            E::StatementChangedRows(..) => "statement_changed_rows",
            E::ToSqlConversionFailure(..) => "to_sql_conversion",
            E::InvalidQuery => "invalid_query",
            E::MultipleStatement => "multiple_statement",
            E::InvalidParameterCount(..) => "invalid_parameter_count",
            _ => "other",
        };
        out.push(Field::new("sqlite_kind", tech(kind)));
        if let Some(code) = self.sqlite_error() {
            out.push(Field::new("sqlite_code", tech(code.extended_code)));
        }
    }
}

/// Records an error as an event with its code, its fields and the codes of its causes.
pub fn report(level: Level, err: &dyn Diagnostic) {
    if !crate::enabled(level) && !crate::has_record_sinks() {
        return;
    }
    let mut fields = Vec::new();
    err.fields(&mut fields);
    let mut causes: Vec<&'static str> = Vec::new();
    let mut c = err.cause();
    while let Some(e) = c {
        causes.push(e.code().code);
        let mut cf = Vec::new();
        e.fields(&mut cf);
        // Fields of causes keep their names; the first one wins on a clash.
        for f in cf {
            if !fields.iter().any(|x: &Field| x.name == f.name) {
                fields.push(f);
            }
        }
        c = e.cause();
        if causes.len() > 16 {
            break;
        }
    }
    if !causes.is_empty() {
        fields.push(Field {
            name: "causes",
            class: Class::Technical,
            value: Value::Str(Cow::Owned(causes.join(" > "))),
        });
    }
    crate::emit(level, err.code(), &fields);
}

/// Wrapper for [`report_any!`](crate::report_any): selects [`ReportDiag`] if the type has a
/// projection, [`ReportNone`] otherwise (autoref specialisation, resolved at compile time).
pub struct Probe<'a, T>(pub &'a T);

#[doc(hidden)]
pub trait ReportDiag {
    fn report_diag(&self);
}

impl<T: Diagnostic> ReportDiag for Probe<'_, T> {
    fn report_diag(&self) {
        report(Level::Warn, self.0);
    }
}

#[doc(hidden)]
pub trait ReportNone {
    fn report_diag(&self);
}

impl<T> ReportNone for &Probe<'_, T> {
    fn report_diag(&self) {}
}

/// Records the projection of an error if its type has one (`report_any!(e)` in a `map_err` that
/// turns the error into text for the user); a no-op for other types.
#[macro_export]
macro_rules! report_any {
    ($e:expr) => {{
        #[allow(unused_imports)]
        use $crate::{ReportDiag as _, ReportNone as _};
        (&$crate::Probe(&$e)).report_diag();
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Wrap(std::io::Error);
    mod c {
        crate::codes! { OPEN = "test.open", "could not open"; }
    }
    impl Diagnostic for Wrap {
        fn code(&self) -> EventCode {
            c::OPEN
        }
        fn cause(&self) -> Option<&dyn Diagnostic> {
            Some(&self.0)
        }
    }

    #[test]
    fn report_any_selects_by_type() {
        let e = std::io::Error::other("x");
        crate::report_any!(e);
        let s = String::from("not a diagnostic");
        crate::report_any!(s);
    }

    #[test]
    fn projection_has_no_message() {
        let e = Wrap(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "CANARY /cases/x.db",
        ));
        let mut f = Vec::new();
        e.fields(&mut f);
        e.cause().expect("cause").fields(&mut f);
        let s = format!("{f:?}");
        assert!(s.contains("NotFound"), "{s}");
        assert!(!s.contains("CANARY"), "{s}");
    }
}
