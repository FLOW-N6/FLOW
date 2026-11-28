//! `flowN6 verification sync|push|pull`: sync device verification with the central DB
//! (ADR 0024). The network code is in `flown6-contrib`; FLOW Explore starts this command as a
//! child process and reads the single JSON line.

use crate::out::{self, CliResult, input};
use flown6_contrib::verification_sync::{self, Mode, SyncReport};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Sub,
}

#[derive(clap::Subcommand)]
pub enum Sub {
    /// Upload the outbox and fetch the coverage snapshot.
    Sync(Common),
    /// Only upload the outbox.
    Push(Common),
    /// Only fetch the coverage snapshot.
    Pull(Common),
}

#[derive(clap::Args)]
pub struct Common {
    /// Address of the central DB (https://…); otherwise `FLOWN6_VERIFICATION_SERVER`.
    #[arg(long)]
    pub server: Option<String>,
    /// Config folder (default as in FLOW Explore: `FLOWN6_CONFIG_DIR`, portable, system).
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
}

pub fn run(a: Args, json: bool) -> CliResult {
    let (mode, c) = match a.command {
        Sub::Sync(c) => (Mode::Sync, c),
        Sub::Push(c) => (Mode::Push, c),
        Sub::Pull(c) => (Mode::Pull, c),
    };
    let server =
        verification_sync::server_url(c.server.as_deref()).map_err(super::mcp::contrib_error)?;
    let config = c
        .config_dir
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()))
        .ok_or_else(|| {
            input(anyhow::anyhow!(
                "config folder unknown: specify --config-dir or set FLOWN6_CONFIG_DIR"
            ))
        })?;
    let dir = flown6_case::verification::reviewer::dir(&config);
    let rep = verification_sync::sync(&server, &dir, mode).map_err(super::mcp::contrib_error)?;
    if json {
        out::json("verification", &rep)?;
    } else {
        print_human(&rep, mode);
    }
    Ok(())
}

fn print_human(rep: &SyncReport, mode: Mode) {
    if mode != Mode::Pull {
        println!(
            "Uploaded: {}, rejected: {}",
            rep.uploaded,
            rep.rejected.len()
        );
        for r in &rep.rejected {
            println!("  {}: {}", r.file, r.error);
        }
        for e in &rep.outbox_errors {
            println!("  Outbox: {e}");
        }
    }
    if mode != Mode::Push {
        match (&rep.coverage, &rep.coverage_error) {
            (Some(c), _) => println!("Coverage: {} entries, as of {}", c.entries, c.generated_at),
            (None, Some(e)) => println!("Coverage not fetched: {e}"),
            (None, None) => {}
        }
    }
}
