//! `flowN6 synthesize --image <path> --file <path> --out <fixture> [--truth <truth.jsonl>]`
//! (rule 4): new file with identical schema and generated contents; with `--truth` the
//! ground truth is rewritten in the same step (`--truth-out`, default `<out-directory>/truth.jsonl`).
//! An existing target is only replaced with `--overwrite`.

use crate::out::{self, CliResult, input, validation};
use flown6_engine::synth::{SynthOptions, synthesize_file};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Image the source file is read from (only read).
    #[arg(long)]
    pub image: PathBuf,
    /// Source file in the image (for LevelDB the directory).
    #[arg(long)]
    pub file: String,
    /// Target (file; for LevelDB a new directory).
    #[arg(long)]
    pub out: PathBuf,
    /// Ground truth in original values, rewritten to the generated values.
    #[arg(long)]
    pub truth: Option<PathBuf>,
    /// Target of the rewritten ground truth.
    #[arg(long)]
    pub truth_out: Option<PathBuf>,
    /// Maximum rows per table (the order of magnitude is kept up to this limit).
    #[arg(long, default_value_t = 10_000)]
    pub max_rows: u64,
    /// Replace an existing `--out` (and `--truth-out`); without it an existing target is exit 1.
    #[arg(long)]
    pub overwrite: bool,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let truth_target = a.truth.as_ref().map(|_| {
        a.truth_out.clone().unwrap_or_else(|| {
            a.out
                .parent()
                .map(|d| d.join("truth.jsonl"))
                .unwrap_or_else(|| PathBuf::from("truth.jsonl"))
        })
    });
    // The fixture and its ground truth never replace a file of the evidence (not even with
    // `--overwrite`).
    for (p, flag) in
        std::iter::once((&a.out, "--out")).chain(truth_target.iter().map(|t| (t, "--truth-out")))
    {
        super::check_not_evidence(&a.image, p, flag)?;
    }
    if !a.overwrite {
        for p in std::iter::once(&a.out).chain(truth_target.iter()) {
            // `symlink_metadata`: also a dangling link or an empty LevelDB directory counts.
            if p.symlink_metadata().is_ok() {
                return Err(input(anyhow::anyhow!(
                    "{} already exists; --overwrite replaces it",
                    p.display()
                )));
            }
        }
    }
    let image = super::open_image(&a.image)?;
    let truth = match &a.truth {
        Some(p) => Some(flown6_catalog::truth::load_truth(p).map_err(input)?),
        None => None,
    };
    let opts = SynthOptions {
        max_rows: a.max_rows,
        ..SynthOptions::default()
    };
    let (rep, rewritten) =
        synthesize_file(image.as_ref(), &a.file, &a.out, truth.as_deref(), &opts).map_err(input)?;
    let mut truth_out = None;
    if let (Some(entries), Some(p)) = (rewritten, truth_target) {
        std::fs::write(&p, flown6_catalog::truth::write_truth(&entries)).map_err(input)?;
        truth_out = Some(p.display().to_string());
    }
    if json {
        out::json(
            "synthesize",
            &serde_json::json!({ "report": rep, "truth_out": truth_out }),
        )?;
    } else {
        println!(
            "{} → {} (sha256 {})",
            rep.source_path, rep.out, rep.out_sha256
        );
        for t in &rep.tables {
            println!("  {}: {} of {} rows", t.name, t.rows, t.source_rows);
        }
        if let (Some(t), Some(p)) = (&rep.truth, &truth_out) {
            println!(
                "Ground truth: {} entries, {} values rewritten → {p}",
                t.entries, t.rewritten_values
            );
            for u in &t.unmapped {
                eprintln!("Warning: {u} not found in the source – value unchanged, please check");
            }
        }
        for w in &rep.warnings {
            eprintln!("Warning: {w}");
        }
    }
    if rep.pii_hits > 0 {
        return Err(validation(anyhow::anyhow!(
            "PII gate: {} hits in the generated file (flowN6 validate shows details)",
            rep.pii_hits
        )));
    }
    Ok(())
}
