//! `flowN6 truth extract --in truth/ --out truth.jsonl [--tolerance 90]`: material → ground truth via
//! the user's model (own key or local model). Asks before sending and before writing.

use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: TruthCommand,
}

#[derive(clap::Subcommand)]
pub enum TruthCommand {
    /// Translate material in truth/ into truth.jsonl (needs a model).
    Extract {
        /// Folder with the material (videos, screenshots, notes).
        #[arg(long = "in")]
        input: PathBuf,
        /// Target ground truth file (`truth.jsonl`).
        #[arg(long)]
        out: PathBuf,
        /// Tolerance window in seconds (the status bar clock is accurate to the minute).
        #[arg(long, default_value_t = 90)]
        tolerance: u32,
        /// Artifact id of the entries (otherwise a placeholder, replaced during synthesis).
        #[arg(long)]
        artifact: Option<String>,
        /// Time zone of the test device as an offset (e.g. +02:00); asked for if not given.
        #[arg(long)]
        utc_offset: Option<String>,
    },
}

pub fn run(a: Args, json: bool) -> CliResult {
    let TruthCommand::Extract {
        input: dir,
        out: out_path,
        tolerance,
        artifact,
        utc_offset,
    } = a.command;
    let offset = match utc_offset {
        Some(s) => Some(
            flown6_contrib::truth_extract::parse_offset(&s)
                .ok_or_else(|| input(anyhow::anyhow!("--utc-offset `{s}` invalid")))?,
        ),
        None => None,
    };
    // A mistyped or missing path is not an empty directory: otherwise `--out` would be silently
    // emptied and the run reported with exit 0 as `draft`.
    if !dir.is_dir() {
        return Err(input(anyhow::anyhow!(
            "--in: material directory not found or not a directory: {}",
            dir.display()
        )));
    }
    let material = !flown6_contrib::truth_extract::scan_material(&dir).is_empty();
    // Without material no model is needed (result draft); with material one must be configured.
    let model = if material {
        Some(flown6_contrib::model::ModelConfig::from_env().map_err(super::mcp::contrib_error)?)
    } else {
        None
    };
    let tmp = flown6_contrib::truth_extract::tempdir().map_err(super::mcp::contrib_error)?;
    let opts = flown6_contrib::truth_extract::ExtractOptions {
        input: &dir,
        out: &out_path,
        tolerance,
        artifact: artifact.as_deref().unwrap_or("<artifact>"),
        utc_offset_s: offset,
        transcript: None,
        tmp: tmp.path(),
    };
    let mut p = flown6_contrib::prompt::StdPrompter;
    let rep = flown6_contrib::truth_extract::run(
        &opts,
        model
            .as_ref()
            .map(|m| m as &dyn flown6_contrib::model::Model),
        &mut p,
    )
    .map_err(super::mcp::contrib_error)?;
    if json {
        return out::json("truth", &rep);
    }
    println!(
        "{} entries ({} draft) → {} [{}]",
        rep.entries, rep.draft_entries, rep.out, rep.status
    );
    for s in &rep.files_skipped {
        eprintln!("skipped: {s}");
    }
    Ok(())
}
