//! `flowN6 verify <description.yaml> --against <verification-dir>`: check a third-party verification package.
//! On success a `verified_by` entry is suggested for `meta` (it is not added automatically).

use crate::out::{self, CliResult, validation};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Description file (YAML) to check.
    pub description: PathBuf,
    /// Folder of the third-party verification package.
    #[arg(long)]
    pub against: PathBuf,
    /// GitHub name for the `verified_by` suggestion.
    #[arg(long)]
    pub by: Option<String>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let rep = flown6_contrib::verify::verify(&a.description, &a.against, a.by.as_deref())
        .map_err(super::mcp::contrib_error)?;
    if json {
        out::json("verify", &rep)?;
    } else {
        println!(
            "{} {} against {}",
            if rep.passed { "PASS" } else { "FAIL" },
            rep.id,
            rep.package_dir
        );
        println!(
            "  {} rows, {} conversion errors, ground truth {}/{}",
            rep.rows, rep.conversion_errors, rep.truth_matched, rep.truth_entries
        );
        for i in &rep.issues {
            println!("  {i}");
        }
        if let Some(v) = &rep.meta.verified_by {
            println!(
                "Entry for the description file:\nverified_by:\n  - {{ by: {}, package: {}, date: \"{}\"{} }}",
                v.by,
                v.package,
                v.date,
                v.app_version
                    .as_ref()
                    .map(|x| format!(", app_version: \"{x}\""))
                    .unwrap_or_default()
            );
        }
    }
    if !rep.passed {
        return Err(validation(anyhow::anyhow!("Verification failed")));
    }
    Ok(())
}
