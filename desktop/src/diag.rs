//! Diagnostic log and start failures of the desktop programs (ADR 0090, ADR 0091 phase 3).

use flown6_view::{App, ViewOptions};
use std::io::Write;

pub mod codes {
    flown6_log::codes! {
        /// The program could not start (window, webview, case selection).
        START_FAILED = "desktop.start_failed", "program could not start";
        /// The case given at start could not be opened; the program starts with the case selection.
        CASE_OPEN_FAILED = "desktop.case_open_failed", "case could not be opened, starting with the case selection";
        /// FLOW as a node ended with an error.
        NODE_FAILED = "desktop.node_failed", "node stopped with an error";
        /// The file manager could not show a saved file.
        REVEAL_FAILED = "desktop.reveal_failed", "saved file could not be shown in the file manager";
        /// Unknown command line option.
        BAD_OPTION = "desktop.bad_option", "unknown command line option";
    }
}

/// Program name in the diagnostic log.
pub fn program(app: App) -> &'static str {
    match app {
        App::Flow => "flow",
        App::Imager => "flow-acquire",
        App::Processing => "flow-process",
        App::Viewer => "flow-explore",
        App::Analyse => "flow-identify",
    }
}

/// Diagnostic log in `<config>/logs/` and panic hook; first thing after the worker check.
pub fn init(app: App) {
    flown6_log::init(flown6_log::Options {
        program: program(app),
        version: env!("CARGO_PKG_VERSION"),
        config_dir: flown6_view::launcher::config_dir(&ViewOptions::default()),
        panic_hook: true,
    });
}

/// Text for the person at the terminal (usage, node status). Not diagnostics: those are events.
pub fn say(msg: &str) {
    let _ = writeln!(std::io::stderr(), "{msg}");
}

/// Text on stdout for the person at the terminal (`--help`).
pub fn say_out(msg: &str) {
    let _ = writeln!(std::io::stdout(), "{msg}");
}

/// The program cannot start: event, a native message (release builds have no console) and exit 4.
pub fn fatal(msg: &str) -> ! {
    flown6_log::error!(codes::START_FAILED);
    say(msg);
    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("FLOW")
        .set_description(msg)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
    std::process::exit(4);
}
