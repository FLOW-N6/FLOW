//! `flowN6 diagnose`: the diagnostic report (ADR 0090 §7, ADR 0091 phase 8). Shown in full;
//! nothing is sent. To report a problem, open the printed address (a prefilled GitHub issue) and
//! submit it there, or attach the file written with `--save`.

use crate::out::{self, CliResult, input};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    /// Also write the report to this file (to attach to an issue or send on).
    #[arg(long)]
    pub save: Option<PathBuf>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let dir = flown6_log::dirs::config_dir().map(|d| d.join("logs"));
    let r = flown6_log::report::build(dir.as_deref(), "Command line (flowN6)");
    if let Some(p) = &a.save {
        std::fs::write(p, &r.text).map_err(input)?;
    }
    if json {
        return out::json("diagnose", &r);
    }
    print!("{}", r.text);
    println!();
    println!(
        "Nothing has been sent. To report the problem, open this address and submit the issue:"
    );
    println!("{}", r.issue_url);
    if r.truncated {
        println!("The report in the address is shortened; attach the full report (--save).");
    }
    Ok(())
}
