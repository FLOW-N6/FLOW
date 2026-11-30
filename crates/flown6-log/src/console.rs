//! The terminal: output for the person running a program, and events shown to them.
//!
//! [`say`] and [`say_out`] are for text meant for the operator (the address a server listens on,
//! an interactive question, a result). They are not diagnostics: those are events. Library code
//! uses them only where it talks to the operator on purpose.
//!
//! [`Console`] shows events at `warn` and above on stderr for long-running commands at a terminal
//! (`flowN6 view`, `flowN6 node`), technical class at most, like the diagnostic log.

use crate::{Class, Event, Level, Sink};
use std::io::Write;

/// A line for the operator on stderr.
pub fn say(msg: &str) {
    let _ = writeln!(std::io::stderr(), "{msg}");
}

/// A line for the operator on stdout.
pub fn say_out(msg: &str) {
    let _ = writeln!(std::io::stdout(), "{msg}");
}

/// Sink printing events at `warn` and above as one short line each.
pub struct Console;

impl Sink for Console {
    fn max_class(&self) -> Class {
        Class::Technical
    }

    fn accepts(&self, ev: &Event<'_>) -> bool {
        ev.level <= Level::Warn
    }

    fn write(&self, ev: &Event<'_>) {
        let mut line = format!(
            "{}: {} {} ({})",
            crate::program(),
            ev.level.as_str(),
            ev.code.message,
            ev.code.code
        );
        for f in ev.fields {
            line.push_str(&format!(" {}={}", f.name, f.value.to_json()));
        }
        say(&line);
    }
}
