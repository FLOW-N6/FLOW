//! Diagnostic events of the CLI (ADR 0090). What the user sees on stdout/stderr is unchanged; the
//! diagnostic log gets the command name and, on failure, the codes of the error chain.

use crate::Command;
use flown6_log::{Diagnostic, Level, tech};

pub mod codes {
    flown6_log::codes! {
        /// A command started; fields: command.
        COMMAND_START = "cli.command_start", "command started";
        /// A command failed; fields: command exit code, codes of the error chain.
        COMMAND_FAILED = "cli.command_failed", "command failed";
    }
}

/// Name of the subcommand (compiled in, never from the command line).
pub fn command_name(c: &Command) -> &'static str {
    match c {
        Command::Run(_) => "run",
        Command::Validate(_) => "validate",
        Command::Importer(_) => "importer",
        Command::Detect(_) => "detect",
        Command::Inspect(_) => "inspect",
        Command::List(_) => "list",
        Command::Lists(_) => "lists",
        Command::Sample(_) => "sample",
        Command::Extract(_) => "extract",
        Command::Enrich(_) => "enrich",
        Command::Embed(_) => "embed",
        Command::Ai(_) => "ai",
        Command::Merge(_) => "merge",
        Command::Fall(_) => "fall",
        Command::Export(_) => "export",
        Command::Portable(_) => "portable",
        Command::View(_) => "view",
        Command::Node(_) => "node",
        Command::Synthesize(_) => "synthesize",
        Command::Image(_) => "image",
        Command::Live(_) => "live",
        Command::Findings(_) => "findings",
        Command::Share(_) => "share",
        Command::Verify(_) => "verify",
        Command::Verification(_) => "verification",
        Command::Truth(_) => "truth",
        Command::Mcp(_) => "mcp",
        Command::Contribute(_) => "contribute",
        Command::ModelCheck(_) => "model-check",
        Command::Pr(_) => "pr",
        Command::Round(_) => "round",
        Command::Version(_) => "version",
        Command::Audit(_) => "audit",
        Command::Diagnose(_) => "diagnose",
    }
}

pub fn command_start(c: &Command) {
    flown6_log::info!(codes::COMMAND_START, command = tech(command_name(c)));
    // Long-running servers at a terminal: warnings and errors also on stderr (code and technical
    // fields only, like the diagnostic log).
    if matches!(c, Command::View(_) | Command::Node(_)) {
        flown6_log::add_sink(std::sync::Arc::new(flown6_log::Console));
    }
}

/// Records a failed command: exit code and the projections of every error in the chain that has
/// one. Error texts are never recorded.
pub fn command_failed(e: &anyhow::Error, exit: i32) {
    let mut chain: Vec<&'static str> = Vec::new();
    for cause in e.chain() {
        if let Some(d) = projection(cause) {
            flown6_log::report(Level::Warn, d);
            chain.push(d.code().code);
        } else {
            chain.push(flown6_log::codes::FOREIGN_ERROR.code);
        }
    }
    flown6_log::event!(
        Level::Error,
        codes::COMMAND_FAILED,
        exit = tech(exit),
        depth = tech(chain.len())
    );
}

/// The diagnostic projection of an error of the chain, if its type has one.
fn projection<'a>(e: &'a (dyn std::error::Error + 'static)) -> Option<&'a dyn Diagnostic> {
    macro_rules! try_types {
        ($($t:ty),* $(,)?) => {$(
            if let Some(x) = e.downcast_ref::<$t>() {
                return Some(x);
            }
        )*};
    }
    try_types!(
        flown6_engine::runner::EngineError,
        flown6_engine::extract::ExtractError,
        flown6_engine::inspect::ToolError,
        flown6_image::ImageError,
        flown6_case::CaseError,
        flown6_catalog::CatalogError,
        flown6_export::ExportError,
        flown6_contrib::ContribError,
        flown6_acquire::AcquireError,
        flown6_view::ViewError,
        flown6_ai::AiError,
        flown6_net::NetError,
        std::io::Error,
        rusqlite::Error,
        serde_json::Error,
    );
    None
}
