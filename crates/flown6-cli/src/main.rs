//! `flowN6` – only argument parsing and calls into the crates (CLI contract, section 2).
//!
//! Exit codes: 0 success, 1 input error, 2 validation failed, 3 cancelled by
//! the user, 4 internal error. A panic is caught and reported as 4.

mod cancel;
mod cmd;
mod diag;
mod out;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "flowN6", version, about = "FLOW – digs through forensic images", long_about = None)]
pub struct Cli {
    /// Machine-readable output: one JSON object (JSONL for lists) on stdout.
    #[arg(long, global = true)]
    pub json: bool,
    /// `--unlock` before the command (`flowN6 --unlock … run`), still accepted; the option is
    /// documented with the commands that open images.
    #[arg(long, hide = true, value_name = "[TARGET=]KIND:VALUE")]
    pub unlock: Vec<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the catalog against an image and write a case file.
    Run(cmd::run::Args),
    /// Check description files (schema, fixture run, ground truth, determinism, PII gate).
    Validate(cmd::validate::Args),
    /// Own importers (ADR 0089): where FLOW looks for them, which it loads, test one on example data.
    Importer(cmd::importer::Args),
    /// Detect operating systems in the image and look for keystore/keychain files next to them.
    Detect(cmd::detect::Args),
    /// Schema of an SQLite DB, structure of a plist/json/xml, keys of a LevelDB – without contents.
    Inspect(cmd::inspect::Args),
    /// List files in the image, optionally only those not touched by any description file.
    List(cmd::list::Args),
    /// List matching: create, match and show hash and term lists in the sidecar.
    Lists(cmd::lists::Args),
    /// Sample rows of a file (contents in plain text; redacted with `--redact`).
    Sample(cmd::sample::Args),
    /// Copy media from the image into the media store next to the case file.
    Extract(cmd::extract::Args),
    /// AI enrichment of a case: transcribe voice messages, translate texts (settings as in FLOW).
    Enrich(cmd::ai::EnrichArgs),
    /// Embeddings of a case for search by meaning (ADR 0080): create them, or search with them.
    Embed(cmd::ai::EmbedArgs),
    /// AI services: settings, models (download, import, export), quick tests.
    Ai(cmd::ai::Args),
    /// Merge several case files (one image each) into one case.
    Merge(cmd::merge::Args),
    /// Case with several exhibits: create, add exhibits, update the case index.
    Fall(cmd::fall::Args),
    /// Export a case file (jsonl, parquet, case, html).
    Export(cmd::export::Args),
    /// Build a portable case for handing over: case file, all media, notes and FLOW Explore.
    Portable(cmd::portable::Args),
    /// View a case file in the browser (127.0.0.1 only).
    View(cmd::view::Args),
    /// This machine as a node in network mode (TLS in the LAN, paired orchestrators only).
    Node(cmd::node::Args),
    /// Generate a synthetic fixture (and ground truth) from a source file.
    Synthesize(cmd::synthesize::Args),
    /// Create disk images (E01, AFF4, raw), verify them and list storage devices.
    Image(cmd::image::Args),
    /// Running system: acquire volatile data and RAM (before the disk image).
    Live(cmd::live::Args),
    /// Print findings for a package (data, not instructions).
    Findings(cmd::findings::Args),
    /// Assemble a verification package (level 1 redacted, level 2 raw) in staging/.
    Share(cmd::share::Args),
    /// Check a description file against a third-party verification package.
    Verify(cmd::verify::Args),
    /// Sync device verification with the central DB (upload outbox, fetch coverage).
    Verification(cmd::verification::Args),
    /// Translate ground truth material (videos, screenshots, notes) into truth.jsonl.
    Truth(cmd::truth::Args),
    /// MCP server over stdio (tools for agents).
    Mcp(cmd::mcp::Args),
    /// Guided contribution mode (interactive).
    Contribute(cmd::contribute::Args),
    /// Connection test for the model configured for `contribute`: does it answer, does it call tools?
    ModelCheck(cmd::model_check::Args),
    /// Show the diff of staging/, wait for `yes`, create a pull request or issue (interactive).
    Pr(cmd::pr::Args),
    /// Analysis rounds of a case (FLOW Identify in case mode): list, accept verification, discard.
    Round(cmd::round::Args),
    /// Engine, schema and catalog version.
    Version(cmd::version::Args),
    /// Check the activity log of a case (seals, ADR 0090).
    Audit(cmd::audit::Args),
    /// Diagnostic report to report a problem (technical events only; nothing is sent).
    Diagnose(cmd::diagnose::Args),
}

fn main() {
    // ffmpeg fetched in FLOW (ADR 0074) → FLOWN6_FFMPEG, before any thread.
    flown6_view::tools::apply_env(&flown6_view::ViewOptions::default());
    // Before the process's first SQLite connection (only effective then).
    flown6_view::pool::tune_sqlite();
    // Processing child process of FLOW (ADR 0065)?
    if let Some(code) = flown6_view::maybe_run_worker() {
        std::process::exit(code);
    }
    // Diagnostic log (ADR 0090): `<config>/logs/flowN6.jsonl`, technical class at most.
    flown6_log::init(flown6_log::Options {
        program: "flowN6",
        version: env!("CARGO_PKG_VERSION"),
        config_dir: flown6_log::dirs::config_dir(),
        panic_hook: false,
    });
    // clap reports argument errors with exit 2; the CLI contract wants 1 (input error) for that.
    // `--help` and `--version` are success (0).
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            std::process::exit(if e.use_stderr() { out::EXIT_INPUT } else { 0 });
        }
    };
    // Panics do not show up as exit code 101 but as internal error (4).
    std::panic::set_hook(Box::new(|info| {
        // `println!` to a closed pipe (`flowN6 list … | head`) is not an error of the
        // program: end quietly instead of "internal error" and exit 4.
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        if msg.starts_with("failed printing to stdout")
            && (msg.contains("Broken pipe")
                || msg.contains("os error 32")
                || (cfg!(windows)
                    && (msg.contains("os error 109") || msg.contains("os error 232"))))
        {
            out::closed_pipe_exit();
        }
        // Recorded with location and code only (ADR 0090 §6.3). The message may contain paths or
        // values of the evidence: shown on the terminal in debug builds only.
        flown6_log::record_panic(info);
        if cfg!(debug_assertions) {
            eprintln!("flowN6: internal error: {info}");
        } else {
            eprintln!(
                "flowN6: internal error ({}) at {}",
                flown6_log::codes::PANIC.code,
                flown6_log::panic_location(info)
            );
        }
    }));
    diag::command_start(&cli.command);
    let code = match std::panic::catch_unwind(|| cmd::dispatch(cli)) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            diag::command_failed(&e.error, e.code);
            eprintln!("flowN6: {}", e.error);
            for cause in e.error.chain().skip(1) {
                eprintln!("  caused by: {cause}");
            }
            e.code
        }
        Err(_) => out::EXIT_INTERNAL,
    };
    // Regular end for a supervisor (ADR 0065); without a supervisor it has no effect.
    flown6_guard::clean_exit();
    std::process::exit(code);
}

/// Path default from an environment variable, only as a default for flags.
pub fn env_catalog() -> Option<PathBuf> {
    std::env::var_os("FLOWN6_CATALOG").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    /// Every visible option and argument of every command says what it is for (`--help`).
    #[test]
    fn every_argument_has_help() {
        fn walk(c: &clap::Command, path: &str, missing: &mut Vec<String>) {
            for a in c.get_arguments() {
                let id = a.get_id().as_str();
                if a.is_hide_set() || id == "help" || id == "version" || a.is_global_set() {
                    continue;
                }
                if a.get_help().is_none() && a.get_long_help().is_none() {
                    missing.push(format!("{path} {id}"));
                }
            }
            for s in c.get_subcommands() {
                if s.get_name() != "help" {
                    walk(s, &format!("{path} {}", s.get_name()), missing);
                }
            }
        }
        let mut c = super::Cli::command();
        c.build();
        let mut missing = vec![];
        walk(&c, "flowN6", &mut missing);
        assert!(
            missing.is_empty(),
            "without help text:\n{}",
            missing.join("\n")
        );
    }
}
